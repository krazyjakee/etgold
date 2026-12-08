#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: barn.

Large WWII European timber-and-stone agricultural barn in id Tech 3 Z-up
coordinates (32 units = 1 m, ground origin Z = 0, forward axis -Y, ridge along X,
plinth sunk to Z = -24u so sloped valley terrain never gaps).

Exact footprint & openings matching `crates/etgold-modkit/src/showcase/props.rs`:
  - Outer walls: X in [-320, +320] (640u), Y in [-224, +224] (448u), wall_t = 16u
  - Roof eaves:  X in [-344, +344] (688u), Y in [-248, +248] (496u), 40-deg pitch
  - Vertical:    Z in [-24, +421] (445u total; stone plinth -24..48u, walls 48..232u)
  - -X / +X gable bays: 192w x 208h (y in [-96, +96], z in [0, 208]) drive-through
    with hinged open Z-braced double barn doors folded back against the walls
  - -Y front wall: personnel door x in [-220, -140], z in [0, 112] (80w x 112h)
                   + high hayloft window x in [+28, +92], z in [150, 200] (64w x 50h)
  - +Y back wall:  high hayloft windows x in [-92, -28] and [+128, +192], z in [150, 200]

Usage:
    blender --background --python maps/ironvalley/props/barn/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/barn/textures.json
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
SHARED_TEX = PROP_DIR.parent / "_shared" / "textures"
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
HALF_X = 320.0             # Outer timber wall X: -320 .. +320 (640u)
HALF_Y = 224.0             # Outer timber wall Y: -224 .. +224 (448u)
WALL_T = 16.0              # Wall thickness
INNER_X = HALF_X - WALL_T  # 304.0
INNER_Y = HALF_Y - WALL_T  # 208.0

OVERHANG = 24.0
ROOF_HALF_X = HALF_X + OVERHANG  # 344.0 -> 688u total X
ROOF_HALF_Y = HALF_Y + OVERHANG  # 248.0 -> 496u total Y

SINK_Z = -24.0             # Sunk stone foundation underside
FLOOR_Z = 4.0              # Interior plank floor surface (raised 4u above ground to prevent terrain Z-fighting)
PLINTH_TOP_Z = 48.0        # Top of dark stone foundation plinth
WALL_TOP_Z = 232.0         # Wall eave plate top

PITCH_DEG = 40.0
PITCH_RAD = math.radians(PITCH_DEG)
TAN_P = math.tan(PITCH_RAD)
SIN_P = math.sin(PITCH_RAD)
COS_P = math.cos(PITCH_RAD)

RIDGE_Z = WALL_TOP_Z + HALF_Y * TAN_P        # ~419.958u
EAVE_Z = WALL_TOP_Z - OVERHANG * TAN_P       # ~211.862u
RIDGE_CAP_TOP_Z = 421.0                      # Exact 421 - (-24) = 445.0u total Z
ROOF_THICK = 10.0

# Exact openings (matching props.rs, preserving full clear heights above raised FLOOR_Z = 4.0)
BAY_HALF_W = 96.0          # 192w drive-through bay on -X and +X (y in [-96, +96])
BAY_H = FLOOR_Z + 208.0    # 212.0 (exact 208h clear opening above FLOOR_Z)

DOOR_X0, DOOR_X1 = -220.0, -140.0  # -Y personnel door at x = -180 (80w x 112h)
DOOR_H = FLOOR_Z + 112.0           # 116.0 (exact 112h clear opening above FLOOR_Z)

WIN_Z0, WIN_Z1 = 150.0, 200.0
FRONT_WIN = (28.0, 92.0)           # -Y hayloft window at x = +60 (64w)
BACK_WINS = ((-92.0, -28.0), (128.0, 192.0))  # +Y hayloft windows at x = -60, +160

# Structural timber bay post X positions (symmetric on -Y and +Y, clear of all openings)
BAY_POST_XS = (-112.0, 112.0)
TRUSS_XS = (-216.0, -112.0, 0.0, 112.0, 216.0)

# ---------------------------------------------------------------------------
# Fightable interior: two hay lofts flanking the X drive-through lane (|y| < 96 stays clear and
# full 208u tall for vehicles), reached by a timber stair (north) and a ladder (south).
# ---------------------------------------------------------------------------
LOFT_TOP_Z = 120.0         # Loft walking surface (back-wall hayloft window sills sit 30u above)
LOFT_T = 8.0               # Loft plank deck thickness (deck Z = 112 .. 120)
LOFT_EDGE_Y = 104.0        # Loft decks span |y| in [104, 208]
# North (+Y) loft: full length; stairwell cut out of the deck above the stair flight.
N_LOFT_X = (-INNER_X, INNER_X)
STAIR_X0, STAIR_X1 = 96.0, 288.0          # 8 steps x 24u run, rising toward +X
STAIR_Y0, STAIR_Y1 = LOFT_EDGE_Y, 160.0   # 56u wide flight against the loft edge
STAIR_STEPS = 8
STAIR_RISE = (LOFT_TOP_Z - FLOOR_Z) / STAIR_STEPS   # 14.5u risers
# South (-Y) loft: east of the personnel door, reached by a ladder on its west face.
S_LOFT_X = (-24.0, INNER_X)
LADDER_Y = (-176.0, -144.0)
PARAPET_H = 40.0           # Loft-edge plank parapets: crouch cover with drop-down gaps


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


# ---------------------------------------------------------------------------
# Material mesh accumulator (keeps render_primitives == number of materials!)
# ---------------------------------------------------------------------------
class MaterialMeshAccumulator:
    """Accumulates procedural geometry into a single BMesh per material."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_box_uv(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        z_origin: float = 0.0,
    ) -> None:
        inv_u = 1.0 / max(1e-4, float(tile_u))
        inv_v = 1.0 / max(1e-4, float(tile_v))
        ou, ov = uv_offset
        for face in faces:
            face.normal_update()
            n = face.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            for loop in face.loops:
                co = loop.vert.co
                if az >= ax and az >= ay:
                    u, v = co.x * inv_u + ou, co.y * inv_v + ov
                elif ax >= ay:
                    u, v = co.y * inv_u + ou, (co.z - z_origin) * inv_v + ov
                else:
                    u, v = co.x * inv_u + ou, (co.z - z_origin) * inv_v + ov
                if rot90:
                    u, v = v, u
                loop[self.uv_layer].uv = (u, v)

    def _apply_local_uv(
        self,
        faces: list[bmesh.types.BMFace],
        inv_mat: Matrix,
        *,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        """Project UVs in the local unrotated box frame (ideal for angled beams, doors, roof slopes)."""
        inv_u = 1.0 / max(1e-4, float(tile_u))
        inv_v = 1.0 / max(1e-4, float(tile_v))
        ou, ov = uv_offset
        rot3 = inv_mat.to_3x3()
        for face in faces:
            face.normal_update()
            ln = (rot3 @ face.normal).normalized()
            ax, ay, az = abs(ln.x), abs(ln.y), abs(ln.z)
            for loop in face.loops:
                lco = inv_mat @ loop.vert.co
                if az >= ax and az >= ay:
                    u, v = lco.x * inv_u + ou, lco.y * inv_v + ov
                elif ax >= ay:
                    u, v = lco.y * inv_u + ou, lco.z * inv_v + ov
                else:
                    u, v = lco.x * inv_u + ou, lco.z * inv_v + ov
                if rot90:
                    u, v = v, u
                loop[self.uv_layer].uv = (u, v)

    def add_box(
        self,
        center: Sequence[float],
        size: Sequence[float],
        *,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        bevel: float = 0.0,
        bevel_segments: int = 1,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        local_uv: bool = False,
        z_origin: float = 0.0,
    ) -> None:
        sx, sy, sz = float(size[0]), float(size[1]), float(size[2])
        if sx <= 1e-4 or sy <= 1e-4 or sz <= 1e-4:
            return
        res = bmesh.ops.create_cube(self.bm, size=1.0)
        verts = res["verts"]
        vert_set = set(verts)
        bmesh.ops.transform(self.bm, matrix=Matrix.Diagonal((sx, sy, sz, 1.0)), verts=verts)

        if bevel > 0.0:
            edges = [e for e in self.bm.edges if e.verts[0] in vert_set and e.verts[1] in vert_set]
            bev = bmesh.ops.bevel(
                self.bm,
                geom=edges,
                offset=float(bevel),
                segments=int(bevel_segments),
                affect="EDGES",
                clamp_overlap=True,
            )
            for v in bev.get("verts", []):
                vert_set.add(v)
            vert_set = {v for v in vert_set if v.is_valid}

        rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_mat = Matrix.Translation(Vector(center))
        xform = trans_mat @ rot_mat
        bmesh.ops.transform(self.bm, matrix=xform, verts=list(vert_set))

        new_faces = [f for f in self.bm.faces if all(v in vert_set for v in f.verts)]
        if local_uv:
            self._apply_local_uv(
                new_faces,
                xform.inverted(),
                tile_u=tile_u,
                tile_v=tile_v,
                uv_offset=uv_offset,
                rot90=rot90,
            )
        else:
            self._apply_box_uv(
                new_faces,
                tile_u=tile_u,
                tile_v=tile_v,
                uv_offset=uv_offset,
                rot90=rot90,
                z_origin=z_origin,
            )

    def add_bounds_box(
        self,
        lo: Sequence[float],
        hi: Sequence[float],
        *,
        bevel: float = 0.0,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        local_uv: bool = False,
        z_origin: float = 0.0,
    ) -> None:
        cx = 0.5 * (lo[0] + hi[0])
        cy = 0.5 * (lo[1] + hi[1])
        cz = 0.5 * (lo[2] + hi[2])
        sx = abs(hi[0] - lo[0])
        sy = abs(hi[1] - lo[1])
        sz = abs(hi[2] - lo[2])
        self.add_box(
            (cx, cy, cz),
            (sx, sy, sz),
            bevel=bevel,
            tile_u=tile_u,
            tile_v=tile_v,
            uv_offset=uv_offset,
            rot90=rot90,
            local_uv=local_uv,
            z_origin=z_origin,
        )

    def add_beam(
        self,
        p0: Sequence[float],
        p1: Sequence[float],
        width: float,
        depth: float,
        *,
        up_hint: Sequence[float] = (0.0, 0.0, 1.0),
        bevel: float = 0.6,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
    ) -> None:
        """Create an oriented timber beam between p0 and p1 with grain aligned along beam X axis."""
        v0 = Vector(p0)
        v1 = Vector(p1)
        delta = v1 - v0
        length = delta.length
        if length <= 1e-4:
            return
        x_axis = delta.normalized()
        up = Vector(up_hint).normalized()
        if abs(x_axis.dot(up)) > 0.98:
            up = Vector((1.0, 0.0, 0.0)) if abs(x_axis.x) < 0.9 else Vector((0.0, 1.0, 0.0))
        y_axis = up.cross(x_axis).normalized()
        z_axis = x_axis.cross(y_axis).normalized()

        res = bmesh.ops.create_cube(self.bm, size=1.0)
        verts = res["verts"]
        vert_set = set(verts)
        bmesh.ops.transform(self.bm, matrix=Matrix.Diagonal((length, width, depth, 1.0)), verts=verts)

        if bevel > 0.0:
            edges = [e for e in self.bm.edges if e.verts[0] in vert_set and e.verts[1] in vert_set]
            bev = bmesh.ops.bevel(
                self.bm,
                geom=edges,
                offset=float(bevel),
                segments=1,
                affect="EDGES",
                clamp_overlap=True,
            )
            for v in bev.get("verts", []):
                vert_set.add(v)
            vert_set = {v for v in vert_set if v.is_valid}

        center = 0.5 * (v0 + v1)
        basis = Matrix((
            (x_axis.x, y_axis.x, z_axis.x, center.x),
            (x_axis.y, y_axis.y, z_axis.y, center.y),
            (x_axis.z, y_axis.z, z_axis.z, center.z),
            (0.0, 0.0, 0.0, 1.0),
        ))
        bmesh.ops.transform(self.bm, matrix=basis, verts=list(vert_set))

        new_faces = [f for f in self.bm.faces if all(v in vert_set for v in f.verts)]
        # Keep U along beam length (x_axis) and offset U into 0.05..0.42 dark plank band of wood_m06a
        self._apply_local_uv(
            new_faces,
            basis.inverted(),
            tile_u=tile_u,
            tile_v=tile_v,
            uv_offset=(0.15, 0.15),
        )

    def add_prism_x(
        self,
        x0: float,
        x1: float,
        profile_yz: Sequence[tuple[float, float]],
        *,
        tile_u: float = 128.0,
        tile_v: float = 256.0,
        z_origin: float = 0.0,
    ) -> None:
        """Extrude a 2D (y, z) polygon prism along X from x0 to x1 (great for gable walls & ridge caps)."""
        n = len(profile_yz)
        if n < 3 or abs(x1 - x0) <= 1e-4:
            return
        xa, xb = (x0, x1) if x0 < x1 else (x1, x0)
        front = [self.bm.verts.new((xa, float(y), float(z))) for y, z in profile_yz]
        back = [self.bm.verts.new((xb, float(y), float(z))) for y, z in profile_yz]
        new_faces: list[bmesh.types.BMFace] = []
        new_faces.append(self.bm.faces.new(list(reversed(front))))
        new_faces.append(self.bm.faces.new(back))
        for i in range(n):
            j = (i + 1) % n
            new_faces.append(self.bm.faces.new([front[i], front[j], back[j], back[i]]))
        bmesh.ops.recalc_face_normals(self.bm, faces=new_faces)
        self._apply_box_uv(new_faces, tile_u=tile_u, tile_v=tile_v, z_origin=z_origin)

    def add_prism_y(
        self,
        y0: float,
        y1: float,
        profile_xz: Sequence[tuple[float, float]],
        *,
        tile_u: float = 96.0,
        tile_v: float = 96.0,
        z_origin: float = 0.0,
    ) -> None:
        """Extrude a 2D (x, z) polygon prism along Y from y0 to y1 (great for bay approach ramps)."""
        n = len(profile_xz)
        if n < 3 or abs(y1 - y0) <= 1e-4:
            return
        ya, yb = (y0, y1) if y0 < y1 else (y1, y0)
        front = [self.bm.verts.new((float(x), ya, float(z))) for x, z in profile_xz]
        back = [self.bm.verts.new((float(x), yb, float(z))) for x, z in profile_xz]
        new_faces: list[bmesh.types.BMFace] = []
        new_faces.append(self.bm.faces.new(list(reversed(front))))
        new_faces.append(self.bm.faces.new(back))
        for i in range(n):
            j = (i + 1) % n
            new_faces.append(self.bm.faces.new([front[i], front[j], back[j], back[i]]))
        bmesh.ops.recalc_face_normals(self.bm, faces=new_faces)
        self._apply_box_uv(new_faces, tile_u=tile_u, tile_v=tile_v, z_origin=z_origin)

    def add_roof_slope(
        self,
        side: float,
        x0: float,
        x1: float,
        y_eave: float,
        z_eave: float,
        z_ridge: float,
        thickness: float,
        *,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
    ) -> None:
        """Add one sloped roof deck slab cleanly mitered at Y = 0 with exact roof-plane shingle UVs."""
        # side = -1.0 (-Y slope) or +1.0 (+Y slope)
        eave_pt = Vector((0.0, side * y_eave, z_eave))
        ridge_pt = Vector((0.0, 0.0, z_ridge))
        up_slope = (ridge_pt - eave_pt).normalized()
        slope_len = (ridge_pt - eave_pt).length
        normal = Vector((0.0, side * SIN_P, COS_P)).normalized()

        if side < 0.0:
            x_axis = Vector((1.0, 0.0, 0.0))
        else:
            x_axis = Vector((-1.0, 0.0, 0.0))
        if x_axis.cross(up_slope).dot(normal) < 0.0:
            x_axis = -x_axis

        # Clean mitered 4-point cross-section in (y, z) meeting vertically at y = 0 so slopes never overlap
        z_ridge_bot = z_ridge - thickness / COS_P
        y_eave_out = side * y_eave
        y_eave_bot = side * (y_eave - thickness * SIN_P)
        z_eave_bot = z_eave - thickness * COS_P
        profile_yz = [
            (0.0, z_ridge),
            (y_eave_out, z_eave),
            (y_eave_bot, z_eave_bot),
            (0.0, z_ridge_bot),
        ]

        xa, xb = (x0, x1) if x0 < x1 else (x1, x0)
        front = [self.bm.verts.new((xa, py, pz)) for py, pz in profile_yz]
        back = [self.bm.verts.new((xb, py, pz)) for py, pz in profile_yz]
        new_faces: list[bmesh.types.BMFace] = [
            self.bm.faces.new(list(reversed(front))),
            self.bm.faces.new(back),
        ]
        for i in range(4):
            j = (i + 1) % 4
            new_faces.append(self.bm.faces.new([front[i], front[j], back[j], back[i]]))
        bmesh.ops.recalc_face_normals(self.bm, faces=new_faces)

        center = 0.5 * (eave_pt + ridge_pt) - normal * (0.5 * thickness)
        center.x = 0.5 * (xa + xb)
        length_x = abs(xb - xa)
        basis = Matrix((
            (x_axis.x, up_slope.x, normal.x, center.x),
            (x_axis.y, up_slope.y, normal.y, center.y),
            (x_axis.z, up_slope.z, normal.z, center.z),
            (0.0, 0.0, 0.0, 1.0),
        ))
        inv_basis = basis.inverted()
        inv_u = 1.0 / tile_u
        inv_v = 1.0 / tile_v
        for face in new_faces:
            face.normal_update()
            for loop in face.loops:
                lco = inv_basis @ loop.vert.co
                u = (lco.x + 0.5 * length_x) * inv_u
                v = (lco.y + 0.5 * slope_len) * inv_v
                loop[self.uv_layer].uv = (u, v)

    def finalize(self) -> bpy.types.Object:
        bmesh.ops.recalc_face_normals(self.bm, faces=self.bm.faces)
        mesh = bpy.data.meshes.new(self.name)
        self.bm.to_mesh(mesh)
        self.bm.free()
        obj = bpy.data.objects.new(self.name, mesh)
        bpy.context.scene.collection.objects.link(obj)
        obj.data.materials.append(self.material)
        return obj


# ---------------------------------------------------------------------------
# Material factory (stock/HD VFS references; the straw bales embed an original texture)
# ---------------------------------------------------------------------------
def make_materials(preview_manifest: dict[str, dict]) -> dict[str, bpy.types.Material]:
    return {
        # Lighter weathered vertical barn boards (concept art 01 / 09 timber barns)
        "wall": prop_lib.make_vfs_material(
            "textures/egypt_wood_sd/wood1a",
            fallback_srgb=(0.3199, 0.2523, 0.1900),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "trim": prop_lib.make_vfs_material(
            "textures/wood/wood_m06a",
            fallback_srgb=(0.1479, 0.1010, 0.0719),
            roughness=0.86,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/wood/wood_m02",
            fallback_srgb=(0.1927, 0.1549, 0.1237),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        # Light grey ashlar stone plinth matching the village quoins
        "plinth": prop_lib.make_vfs_material(
            "textures/castle_wall/castle_c17",
            fallback_srgb=(0.3147, 0.3199, 0.3047),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "roof": prop_lib.make_vfs_material(
            "textures/town_roof/roof_c03a",
            fallback_srgb=(0.1009, 0.0781, 0.0837),
            roughness=0.89,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        # Straw bales: 100% original compressed-straw texture (`../_shared/gen_straw_texture.py`).
        # The stock `textures/props/hay` is a 128x128 dark tangle meant for alpha blending and
        # read as scrambled noise on solid bales.
        "hay": prop_lib.make_original_material(
            "iv_straw_bale",
            SHARED_TEX / "straw_bale_albedo.jpg",
            normal_path=SHARED_TEX / "straw_bale_n.jpg",
            roughness=0.95,
            metallic=0.0,
        ),
    }


# ---------------------------------------------------------------------------
# Wall helper: splits a wall slab around rectangular openings
# ---------------------------------------------------------------------------
def build_split_wall_panels(
    acc: MaterialMeshAccumulator,
    *,
    along_x: bool,
    u0: float,
    u1: float,
    t0: float,
    t1: float,
    z0: float,
    z1: float,
    openings: Sequence[tuple[float, float, float, float]],
    tile_u: float = 128.0,
    tile_v: float = 256.0,
    z_origin: float = PLINTH_TOP_Z,
    bevel: float = 0.0,
) -> None:
    """Emit axis-aligned wall boxes clipped cleanly around rectangular openings (u_lo, u_hi, z_lo, z_hi)."""
    cuts = sorted({u0, u1, *[c for o in openings for c in (max(u0, o[0]), min(u1, o[1]))]})
    for a, b in zip(cuts, cuts[1:]):
        if b - a <= 0.1:
            continue
        mid = 0.5 * (a + b)
        covering = sorted(
            (max(z0, o[2]), min(z1, o[3]))
            for o in openings
            if o[0] <= mid <= o[1] and o[3] > z0 and o[2] < z1
        )
        z_cur = z0
        spans: list[tuple[float, float]] = []
        for oz0, oz1 in covering:
            if oz0 - z_cur > 0.1:
                spans.append((z_cur, oz0))
            z_cur = max(z_cur, oz1)
        if z1 - z_cur > 0.1:
            spans.append((z_cur, z1))
        for za, zb in spans:
            if along_x:
                acc.add_bounds_box(
                    (a, t0, za),
                    (b, t1, zb),
                    bevel=bevel,
                    tile_u=tile_u,
                    tile_v=tile_v,
                    z_origin=z_origin,
                )
            else:
                acc.add_bounds_box(
                    (t0, a, za),
                    (t1, b, zb),
                    bevel=bevel,
                    tile_u=tile_u,
                    tile_v=tile_v,
                    z_origin=z_origin,
                )


# ---------------------------------------------------------------------------
# Z-braced open timber door leaf helper (barn drive-through & personnel doors)
# ---------------------------------------------------------------------------
def add_z_braced_door_leaf(
    acc_panel: MaterialMeshAccumulator,
    acc_trim: MaterialMeshAccumulator,
    *,
    hinge_pos: Sequence[float],
    width: float,
    height: float,
    thickness: float,
    yaw_deg: float,
    z_braces: int = 2,
) -> None:
    """Build a weathered plank door leaf with perimeter stiles/rails, Z-bracing, and iron-dark straps.

    Local door frame before yaw rotation around +Z at hinge_pos:
      - Local X: 0 .. +width (swinging outward from hinge)
      - Local Y: -thickness/2 .. +thickness/2 (door normal faces -Y and +Y)
      - Local Z: 0 .. +height
    """
    hx, hy, hz = float(hinge_pos[0]), float(hinge_pos[1]), float(hinge_pos[2])
    yaw_rad = math.radians(yaw_deg)
    rot_m = Matrix.Rotation(yaw_rad, 4, "Z")
    base_m = Matrix.Translation(Vector((hx, hy, hz))) @ rot_m

    def emit_local_box(
        acc: MaterialMeshAccumulator,
        lx0: float,
        lx1: float,
        ly0: float,
        ly1: float,
        lz0: float,
        lz1: float,
        *,
        bevel: float = 0.5,
        tile_u: float = 128.0,
        tile_v: float = 128.0,
        rot90: bool = False,
    ) -> None:
        lc = Vector((0.5 * (lx0 + lx1), 0.5 * (ly0 + ly1), 0.5 * (lz0 + lz1)))
        wc = base_m @ lc
        acc.add_box(
            (wc.x, wc.y, wc.z),
            (abs(lx1 - lx0), abs(ly1 - ly0), abs(lz1 - lz0)),
            rotation_deg=(0.0, 0.0, yaw_deg),
            bevel=bevel,
            tile_u=tile_u,
            tile_v=tile_v,
            rot90=rot90,
            local_uv=True,
        )

    # Layered thickness hierarchy (all >= 0.7u separation -> ZERO coplanar faces!):
    #   plank backing: +/- 0.22 * thickness
    #   Z-braces:      +/- 0.36 * thickness (trimmed strictly inside rail/stile bounds)
    #   stiles/rails:  +/- 0.50 * thickness (rails strictly between stiles)
    #   strap hinges:  +/- (0.50 * thickness + 0.9)
    stile_w = 7.5 if width >= 80.0 else 6.0
    rail_h = 8.0 if height >= 160.0 else 6.5
    ht = thickness * 0.5
    pt_half = thickness * 0.22

    # Vertical stiles (hinge side & latch side)
    emit_local_box(acc_trim, 0.0, stile_w, -ht, ht, 0.0, height, bevel=0.0, rot90=True)
    emit_local_box(acc_trim, width - stile_w, width, -ht, ht, 0.0, height, bevel=0.0, rot90=True)

    # Horizontal rails strictly between vertical stiles (bottom, top, and middle rail if double Z-brace)
    emit_local_box(acc_trim, stile_w, width - stile_w, -ht, ht, 0.0, rail_h, bevel=0.0)
    emit_local_box(acc_trim, stile_w, width - stile_w, -ht, ht, height - rail_h, height, bevel=0.0)

    if z_braces >= 2:
        mid_z0 = height * 0.5 - rail_h * 0.5
        mid_z1 = height * 0.5 + rail_h * 0.5
        emit_local_box(acc_trim, stile_w, width - stile_w, -ht, ht, mid_z0, mid_z1, bevel=0.0)
        brace_spans = [(rail_h, mid_z0), (mid_z1, height - rail_h)]
    else:
        brace_spans = [(rail_h, height - rail_h)]

    # Plank backing board split cleanly into each panel span between rails (ZERO coplanar overlap with middle rail!)
    for bz0, bz1 in brace_spans:
        emit_local_box(
            acc_panel,
            stile_w,
            width - stile_w,
            -pt_half,
            pt_half,
            bz0,
            bz1,
            bevel=0.0,
            tile_u=128.0,
            tile_v=256.0,
            rot90=True,
        )

    # Diagonal Z-braces staggered strictly between plank backing (+/-0.22t) and stile faces (+/-0.50t)
    brace_y_thick = thickness * 0.72
    for bz0, bz1 in brace_spans:
        lp0 = Vector((stile_w, 0.0, bz0))
        lp1 = Vector((width - stile_w, 0.0, bz1))
        ldir = (lp1 - lp0).normalized()
        # Trim ends inward so beam corners stay strictly inside the inner rectangle of stiles & rails
        p0 = base_m @ (lp0 + ldir * 4.5)
        p1 = base_m @ (lp1 - ldir * 4.5)
        acc_trim.add_beam(p0, p1, width=brace_y_thick, depth=6.0, up_hint=(0.0, 0.0, 1.0), bevel=0.0)

    # Heavy strap hinges proud of stiles/rails by 0.9u on both faces
    hinge_zs = [height * 0.16, height * 0.50, height * 0.84] if height >= 160.0 else [height * 0.22, height * 0.78]
    strap_len = min(width * 0.55, 44.0)
    for hz_rel in hinge_zs:
        emit_local_box(
            acc_trim,
            -1.5,
            strap_len,
            -ht - 0.9,
            ht + 0.9,
            hz_rel - 2.2,
            hz_rel + 2.2,
            bevel=0.0,
        )


# ---------------------------------------------------------------------------
# Hay lofts, stair, ladder, stalls and hay-bale cover (visual + convex col_* hulls)
# ---------------------------------------------------------------------------
def _box(lo: Sequence[float], hi: Sequence[float]) -> tuple[tuple[float, float, float], tuple[float, float, float]]:
    return (
        (min(lo[0], hi[0]), min(lo[1], hi[1]), min(lo[2], hi[2])),
        (max(lo[0], hi[0]), max(lo[1], hi[1]), max(lo[2], hi[2])),
    )


def loft_layout() -> dict[str, list]:
    """Single source of truth for loft geometry shared by the render meshes and col_* hulls."""
    d = LOFT_TOP_Z - LOFT_T
    z = LOFT_TOP_Z
    decks = [
        # North loft deck pieces around the stairwell (x 96..288, y 104..160)
        _box((N_LOFT_X[0], LOFT_EDGE_Y, d), (STAIR_X0, INNER_Y, z)),
        _box((STAIR_X0, STAIR_Y1, d), (STAIR_X1, INNER_Y, z)),
        _box((STAIR_X1, LOFT_EDGE_Y, d), (N_LOFT_X[1], INNER_Y, z)),
        # South loft deck
        _box((S_LOFT_X[0], -INNER_Y, d), (S_LOFT_X[1], -LOFT_EDGE_Y, z)),
    ]
    t = 4.0
    parapets = [
        # North loft edge (gap x -160..-120 to drop into the stalls / lane)
        _box((N_LOFT_X[0], LOFT_EDGE_Y, z), (-160.0, LOFT_EDGE_Y + t, z + PARAPET_H)),
        _box((-120.0, LOFT_EDGE_Y, z), (STAIR_X0, LOFT_EDGE_Y + t, z + PARAPET_H)),
        # Stairwell rail on deck B (open over the top two treads)
        _box((STAIR_X0, STAIR_Y1, z), (STAIR_X1 - 48.0, STAIR_Y1 + t, z + PARAPET_H)),
        # South loft edge (gap x 100..140)
        _box((S_LOFT_X[0], -LOFT_EDGE_Y - t, z), (100.0, -LOFT_EDGE_Y, z + PARAPET_H)),
        _box((140.0, -LOFT_EDGE_Y - t, z), (S_LOFT_X[1], -LOFT_EDGE_Y, z + PARAPET_H)),
        # South loft west edge (ladder gap y -176..-144)
        _box((S_LOFT_X[0], -INNER_Y, z), (S_LOFT_X[0] + t, LADDER_Y[0], z + PARAPET_H)),
        _box((S_LOFT_X[0], LADDER_Y[1], z), (S_LOFT_X[0] + t, -LOFT_EDGE_Y - t, z + PARAPET_H)),
    ]
    posts = [
        _box((px - 5.0, LOFT_EDGE_Y, FLOOR_Z), (px + 5.0, LOFT_EDGE_Y + 10.0, d))
        for px in (-216.0, -112.0, 0.0, STAIR_X0 - 16.0)
    ] + [
        _box((px - 5.0, -LOFT_EDGE_Y - 10.0, FLOOR_Z), (px + 5.0, -LOFT_EDGE_Y, d))
        for px in (S_LOFT_X[0] + 5.0, 112.0, 216.0)
    ]
    stall_h = 64.0
    stalls = [
        # Chest-high stall partitions under the north loft (96u stalls, open toward the lane)
        _box((x - 4.0, LOFT_EDGE_Y + 20.0, FLOOR_Z), (x + 4.0, INNER_Y - 12.0, FLOOR_Z + stall_h))
        for x in (-160.0, -64.0, 40.0)
    ] + [
        _box((x - 4.0, -INNER_Y + 12.0, FLOOR_Z), (x + 4.0, -LOFT_EDGE_Y - 20.0, FLOOR_Z + stall_h))
        for x in (112.0, 216.0)
    ]
    bz = 34.0
    bales = [
        # (lo, hi) stacks of 56 x 36 x 34 straw bales (cover masses)
        _box((-288.0, 150.0, z), (-232.0, 196.0, z + 2.0 * bz)),
        _box((-60.0, 124.0, z), (-4.0, 160.0, z + bz)),
        _box((-200.0, 170.0, z), (-144.0, 206.0, z + bz)),
        _box((196.0, -196.0, z), (252.0, -150.0, z + 2.0 * bz)),
        _box((24.0, -176.0, z), (80.0, -140.0, z + bz)),
        # Ground-floor stack inside the -160..-64 stall
        _box((-140.0, 150.0, FLOOR_Z), (-84.0, 196.0, FLOOR_Z + 2.0 * bz)),
    ]
    return {"decks": decks, "parapets": parapets, "posts": posts, "stalls": stalls, "bales": bales}


def build_hay_lofts(
    trim: "MaterialMeshAccumulator",
    floor: "MaterialMeshAccumulator",
    wall: "MaterialMeshAccumulator",
    hay: "MaterialMeshAccumulator",
) -> None:
    lay = loft_layout()
    for lo, hi in lay["decks"]:
        floor.add_bounds_box(lo, hi, tile_u=256.0, tile_v=128.0)
    # Edge beams under the open deck edges and joists under the decks
    d = LOFT_TOP_Z - LOFT_T
    trim.add_bounds_box((N_LOFT_X[0], LOFT_EDGE_Y, d - 12.0), (STAIR_X0, LOFT_EDGE_Y + 10.0, d - 0.5), local_uv=True)
    trim.add_bounds_box((STAIR_X0, STAIR_Y1, d - 12.0), (STAIR_X1, STAIR_Y1 + 10.0, d - 0.5), local_uv=True)
    trim.add_bounds_box((S_LOFT_X[0], -LOFT_EDGE_Y - 10.0, d - 12.0), (S_LOFT_X[1], -LOFT_EDGE_Y, d - 0.5), local_uv=True)
    trim.add_bounds_box((S_LOFT_X[0], -INNER_Y, d - 12.0), (S_LOFT_X[0] + 10.0, -LOFT_EDGE_Y - 10.0, d - 0.5), local_uv=True)
    for jx in range(-280, 96, 64):
        trim.add_bounds_box((jx - 3.0, LOFT_EDGE_Y + 10.5, d - 9.0), (jx + 3.0, INNER_Y - 0.5, d - 0.5), local_uv=True)
    for jx in range(8, 304, 64):
        trim.add_bounds_box((jx - 3.0, -INNER_Y + 0.5, d - 9.0), (jx + 3.0, -LOFT_EDGE_Y - 10.5, d - 0.5), local_uv=True)
    for lo, hi in lay["posts"]:
        trim.add_bounds_box(lo, (hi[0], hi[1], hi[2] - 12.0), rot90=True, local_uv=True)
    # Plank parapets with a dark top rail
    for lo, hi in lay["parapets"]:
        wall.add_bounds_box(lo, (hi[0], hi[1], hi[2] - 5.0), tile_u=128.0, tile_v=256.0, z_origin=LOFT_TOP_Z)
        trim.add_bounds_box(
            (lo[0] - 0.6, lo[1] - 0.6, hi[2] - 5.0), (hi[0] + 0.6, hi[1] + 0.6, hi[2]), local_uv=True
        )
    for lo, hi in lay["stalls"]:
        wall.add_bounds_box(lo, (hi[0], hi[1], hi[2] - 5.0), tile_u=128.0, tile_v=256.0, z_origin=FLOOR_Z)
        trim.add_bounds_box((lo[0] - 0.6, lo[1], hi[2] - 5.0), (hi[0] + 0.6, hi[1], hi[2]), local_uv=True)
        trim.add_bounds_box((lo[0] - 0.6, lo[1] - 6.0, FLOOR_Z), (hi[0] + 0.6, lo[1], hi[2] + 4.0), rot90=True, local_uv=True)
    # Straw bales: individual 56 x 36 x 34 bales inside each stack box, slightly jittered
    for i, (lo, hi) in enumerate(lay["bales"]):
        layers = max(1, round((hi[2] - lo[2]) / 34.0))
        for k in range(layers):
            jog = 2.0 if (i + k) % 2 else -2.0
            hay.add_bounds_box(
                (lo[0] + 1.0 + jog, lo[1] + 1.0, lo[2] + 34.0 * k),
                (hi[0] - 1.0 + jog, hi[1] - 1.0, lo[2] + 34.0 * (k + 1) - 0.5),
                bevel=3.0,
                tile_u=64.0,
                tile_v=64.0,
            )
    # Loose straw drifts on both loft decks
    for lo, hi in (((-300.0, 112.0, LOFT_TOP_Z), (-200.0, 204.0, LOFT_TOP_Z + 4.0)), ((240.0, -204.0, LOFT_TOP_Z), (300.0, -112.0, LOFT_TOP_Z + 3.0))):
        hay.add_bounds_box(lo, hi, bevel=1.5, tile_u=96.0, tile_v=96.0)

    # North stair: 8 solid timber steps (14.5u risers, 24u treads) rising toward +X
    run = (STAIR_X1 - STAIR_X0) / STAIR_STEPS
    for i in range(STAIR_STEPS):
        x0 = STAIR_X0 + run * i
        top = FLOOR_Z + STAIR_RISE * (i + 1)
        floor.add_bounds_box((x0, STAIR_Y0 + 2.0, FLOOR_Z), (x0 + run, STAIR_Y1 - 2.0, top), tile_u=128.0, tile_v=64.0)
    # Side stringers
    for sy in (STAIR_Y0, STAIR_Y1 - 2.0):
        trim.add_beam(
            (STAIR_X0 - 4.0, sy + 1.0, FLOOR_Z + 6.0),
            (STAIR_X1, sy + 1.0, LOFT_TOP_Z - 4.0),
            width=2.0,
            depth=14.0,
            up_hint=(0.0, 0.0, 1.0),
            bevel=0.0,
        )

    # South ladder on the loft's west face: two rails + rungs every 16u
    lx = S_LOFT_X[0] - 6.0
    for ly in LADDER_Y:
        trim.add_bounds_box((lx - 3.0, ly - 2.0, FLOOR_Z), (lx + 3.0, ly + 2.0, LOFT_TOP_Z + 36.0), rot90=True, local_uv=True)
    rz = FLOOR_Z + 14.0
    while rz < LOFT_TOP_Z + 30.0:
        trim.add_bounds_box((lx - 2.0, LADDER_Y[0] + 2.0, rz - 1.5), (lx + 2.0, LADDER_Y[1] - 2.0, rz + 1.5), local_uv=True)
        rz += 16.0


def add_hay_loft_collision() -> None:
    lay = loft_layout()

    def col(label: str, surface: str, lo: Sequence[float], hi: Sequence[float], *, clip: bool = False) -> None:
        c = (0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1]), 0.5 * (lo[2] + hi[2]))
        s = (abs(hi[0] - lo[0]), abs(hi[1] - lo[1]), abs(hi[2] - lo[2]))
        prop_lib.add_col_box(label, c, s, surface=surface, clip=clip)

    for i, (lo, hi) in enumerate(lay["decks"]):
        col(f"loft_deck_{i}", "wood", lo, hi)
    for i, (lo, hi) in enumerate(lay["parapets"]):
        col(f"loft_parapet_{i}", "wood", lo, hi)
    for i, (lo, hi) in enumerate(lay["posts"]):
        col(f"loft_post_{i}", "wood", lo, hi)
    for i, (lo, hi) in enumerate(lay["stalls"]):
        col(f"stall_{i}", "wood", lo, hi)
    for i, (lo, hi) in enumerate(lay["bales"]):
        col(f"bales_{i}", "grass", lo, hi)
    # Walkable stair ramp (convex wedge under the tread nosings, 33-degree slope)
    y0, y1 = STAIR_Y0 + 2.0, STAIR_Y1 - 2.0
    x_foot = STAIR_X0 - 8.0
    x_top = STAIR_X1 - (STAIR_X1 - STAIR_X0) / STAIR_STEPS
    ramp = []
    for y in (y0, y1):
        ramp += [
            (x_foot, y, FLOOR_Z),
            (STAIR_X1, y, FLOOR_Z),
            (STAIR_X1, y, LOFT_TOP_Z),
            (x_top, y, LOFT_TOP_Z),
        ]
    prop_lib.add_col_hull("wood_stair_ramp", ramp, surface="")
    # Climbable ladder volume on the south loft's west face. It is mostly air between the rungs,
    # so it only blocks movement (col_clip_ladder_climb keeps SURF_LADDER for climbing); thin
    # solid boxes hug the stiles and rungs drawn in build_hay_lofts. They keep the `ladder`
    # surface too, because ladder detection reads whichever surface the player's trace hits.
    lx = S_LOFT_X[0]
    col("climb", "ladder", (lx - 10.0, LADDER_Y[0], FLOOR_Z), (lx, LADDER_Y[1], LOFT_TOP_Z + 4.0), clip=True)
    vx = lx - 6.0
    for side, ly in zip(("l", "r"), LADDER_Y):
        col(f"stile_{side}", "ladder", (vx - 3.0, ly - 2.0, FLOOR_Z), (vx + 3.0, ly + 2.0, LOFT_TOP_Z + 36.0))
    rz, i = FLOOR_Z + 14.0, 0
    while rz < LOFT_TOP_Z + 30.0:
        col(f"rung_{i}", "ladder", (vx - 2.0, LADDER_Y[0] + 2.0, rz - 1.5), (vx + 2.0, LADDER_Y[1] - 2.0, rz + 1.5))
        rz += 16.0
        i += 1


# ---------------------------------------------------------------------------
# LOD0: Full enterable barn with rich timber framing, doors, trusses & col_*
# ---------------------------------------------------------------------------
def build_lod0(mats: dict[str, bpy.types.Material]) -> None:
    wall = MaterialMeshAccumulator("barn_wall_planks", mats["wall"])
    trim = MaterialMeshAccumulator("barn_timber_trim", mats["trim"])
    floor = MaterialMeshAccumulator("barn_floor_planks", mats["floor"])
    plinth = MaterialMeshAccumulator("barn_stone_plinth", mats["plinth"])
    roof = MaterialMeshAccumulator("barn_roof_shingle", mats["roof"])
    hay = MaterialMeshAccumulator("barn_hay_bales", mats["hay"])

    # Render openings lists per wall: widened around wrapping timber jambs/headers/sills
    # so trim frames line the exact nominal clear openings with ZERO coplanar wall overlap!
    door_jamb_w = 9.0
    door_hdr_h = 11.0
    bay_jamb_w = 13.0
    bay_hdr_h = 12.0
    win_jamb_w = 7.0
    win_sill_h = 7.0
    win_hdr_h = 8.0

    front_openings = [
        (DOOR_X0 - door_jamb_w, DOOR_X1 + door_jamb_w, FLOOR_Z, DOOR_H + door_hdr_h),
        (FRONT_WIN[0] - win_jamb_w, FRONT_WIN[1] + win_jamb_w, WIN_Z0 - win_sill_h, WIN_Z1 + win_hdr_h),
    ]
    back_openings = [
        (BACK_WINS[0][0] - win_jamb_w, BACK_WINS[0][1] + win_jamb_w, WIN_Z0 - win_sill_h, WIN_Z1 + win_hdr_h),
        (BACK_WINS[1][0] - win_jamb_w, BACK_WINS[1][1] + win_jamb_w, WIN_Z0 - win_sill_h, WIN_Z1 + win_hdr_h),
    ]
    gable_openings = [(-BAY_HALF_W - bay_jamb_w, BAY_HALF_W + bay_jamb_w, FLOOR_Z, BAY_H + bay_hdr_h)]

    # -----------------------------------------------------------------------
    # 1. Stone foundation plinth (Z = -24 .. +48u, proud 2.5u on exterior)
    #    Strictly outside floor thresholds & jamb columns so ZERO coplanar faces!
    # -----------------------------------------------------------------------
    plinth_proud = 2.5
    # -Y front plinth (open all the way to SINK_Z in [DOOR_X0, DOOR_X1]; stepped down to FLOOR_Z under jambs)
    build_split_wall_panels(
        plinth,
        along_x=True,
        u0=-HALF_X - plinth_proud,
        u1=HALF_X + plinth_proud,
        t0=-HALF_Y - plinth_proud,
        t1=-INNER_Y,
        z0=SINK_Z,
        z1=PLINTH_TOP_Z,
        openings=[
            (DOOR_X0, DOOR_X1, SINK_Z - 1.0, PLINTH_TOP_Z + 1.0),
            (DOOR_X0 - door_jamb_w, DOOR_X0, FLOOR_Z, PLINTH_TOP_Z + 1.0),
            (DOOR_X1, DOOR_X1 + door_jamb_w, FLOOR_Z, PLINTH_TOP_Z + 1.0),
        ],
        tile_u=96.0,
        tile_v=96.0,
        z_origin=0.0,
        bevel=1.0,
    )
    # Clean personnel doorstep at -Y (Z = -24 .. FLOOR_Z = 4.0, strictly outside wall & between plinth piers)
    plinth.add_bounds_box(
        (DOOR_X0, -HALF_Y - 14.0, SINK_Z),
        (DOOR_X1, -HALF_Y, FLOOR_Z),
        bevel=0.8,
        tile_u=96.0,
        tile_v=96.0,
    )
    # +Y back plinth (continuous)
    plinth.add_bounds_box(
        (-HALF_X - plinth_proud, INNER_Y, SINK_Z),
        (HALF_X + plinth_proud, HALF_Y + plinth_proud, PLINTH_TOP_Z),
        bevel=1.0,
        tile_u=96.0,
        tile_v=96.0,
    )
    # -X and +X gable plinths (strictly outside [-BAY_HALF_W, BAY_HALF_W]; stepped to FLOOR_Z under jambs)
    for x0, x1 in (
        (-HALF_X - plinth_proud, -INNER_X),
        (INNER_X, HALF_X + plinth_proud),
    ):
        build_split_wall_panels(
            plinth,
            along_x=False,
            u0=-INNER_Y,
            u1=INNER_Y,
            t0=x0,
            t1=x1,
            z0=SINK_Z,
            z1=PLINTH_TOP_Z,
            openings=[
                (-BAY_HALF_W, BAY_HALF_W, SINK_Z - 1.0, PLINTH_TOP_Z + 1.0),
                (-BAY_HALF_W - bay_jamb_w, -BAY_HALF_W, FLOOR_Z, PLINTH_TOP_Z + 1.0),
                (BAY_HALF_W, BAY_HALF_W + bay_jamb_w, FLOOR_Z, PLINTH_TOP_Z + 1.0),
            ],
            tile_u=96.0,
            tile_v=96.0,
            z_origin=0.0,
            bevel=1.0,
        )

    # Clean sloped stone approach ramps at -X and +X drive-through bays (Z = 0.5 outside -> 4.0 at ±HALF_X)
    # Strictly inside ±ROOF_HALF_X (±344) and cleanly abutting floor threshold & plinth sides
    ramp_out = ROOF_HALF_X - 4.0  # 340.0 (20u gentle drive-up ramp)
    plinth.add_prism_y(
        -BAY_HALF_W,
        BAY_HALF_W,
        [(-ramp_out, SINK_Z), (-HALF_X, SINK_Z), (-HALF_X, FLOOR_Z), (-ramp_out, 0.5)],
        tile_u=96.0,
        tile_v=96.0,
    )
    plinth.add_prism_y(
        -BAY_HALF_W,
        BAY_HALF_W,
        [(HALF_X, SINK_Z), (ramp_out, SINK_Z), (ramp_out, 0.5), (HALF_X, FLOOR_Z)],
        tile_u=96.0,
        tile_v=96.0,
    )

    # -----------------------------------------------------------------------
    # 2. Interior plank floor (Z = -24 .. +4u, seamless through all thresholds)
    # -----------------------------------------------------------------------
    floor.add_bounds_box(
        (-INNER_X, -INNER_Y, SINK_Z),
        (INNER_X, INNER_Y, FLOOR_Z),
        tile_u=256.0,
        tile_v=128.0,
    )
    # Threshold plank strips through the -X and +X drive-through bays (cleanly abutting plinth & ramps)
    for x0, x1 in ((-HALF_X, -INNER_X), (INNER_X, HALF_X)):
        floor.add_bounds_box(
            (x0, -BAY_HALF_W, SINK_Z),
            (x1, BAY_HALF_W, FLOOR_Z),
            tile_u=256.0,
            tile_v=128.0,
        )
    # Threshold plank strip through the -Y personnel door (cleanly abutting plinth & doorstep)
    floor.add_bounds_box(
        (DOOR_X0, -HALF_Y, SINK_Z),
        (DOOR_X1, -INNER_Y, FLOOR_Z),
        tile_u=256.0,
        tile_v=128.0,
    )

    # -----------------------------------------------------------------------
    # 3. Weathered vertical timber walls (Z = 48 .. 232u) & gable triangles
    # -----------------------------------------------------------------------
    # -Y front wall
    build_split_wall_panels(
        wall,
        along_x=True,
        u0=-HALF_X,
        u1=HALF_X,
        t0=-HALF_Y,
        t1=-INNER_Y,
        z0=PLINTH_TOP_Z,
        z1=WALL_TOP_Z,
        openings=front_openings,
        tile_u=128.0,
        tile_v=256.0,
        z_origin=PLINTH_TOP_Z,
    )
    # +Y back wall
    build_split_wall_panels(
        wall,
        along_x=True,
        u0=-HALF_X,
        u1=HALF_X,
        t0=INNER_Y,
        t1=HALF_Y,
        z0=PLINTH_TOP_Z,
        z1=WALL_TOP_Z,
        openings=back_openings,
        tile_u=128.0,
        tile_v=256.0,
        z_origin=PLINTH_TOP_Z,
    )
    # -X and +X gable lower walls (between -INNER_Y and +INNER_Y)
    for x0, x1 in ((-HALF_X, -INNER_X), (INNER_X, HALF_X)):
        build_split_wall_panels(
            wall,
            along_x=False,
            u0=-INNER_Y,
            u1=INNER_Y,
            t0=x0,
            t1=x1,
            z0=PLINTH_TOP_Z,
            z1=WALL_TOP_Z,
            openings=gable_openings,
            tile_u=128.0,
            tile_v=256.0,
            z_origin=PLINTH_TOP_Z,
        )
        # Gable triangle wall (starts cleanly at WALL_TOP_Z with ZERO overlap with lower walls!)
        z_base = WALL_TOP_Z
        z_peak = RIDGE_Z - 6.0
        wall.add_prism_x(
            x0,
            x1,
            [(-HALF_Y, z_base), (HALF_Y, z_base), (0.0, z_peak)],
            tile_u=128.0,
            tile_v=256.0,
            z_origin=z_base - 64.0,
        )

    # -----------------------------------------------------------------------
    # 4. Bold dark exterior timber framing (posts, sill/eave beams, knee braces)
    #    Every member cleanly abuts or staggers by >= 0.6u -> ZERO coplanar faces!
    # -----------------------------------------------------------------------
    # 4 massive corner posts (proud 4u on exterior, spanning Z = 46.0 .. 231.4)
    # Bottom at 46.0 avoids wall bottom 48.0; top at 231.4 avoids wall top 232.0
    corner_z0 = PLINTH_TOP_Z - 2.0
    corner_z1 = WALL_TOP_Z - 0.6
    corner_in_x = HALF_X - 12.0   # 308.0
    corner_in_y = HALF_Y - 12.0   # 212.0
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            cx = sx * (HALF_X - 4.0)
            cy = sy * (HALF_Y - 4.0)
            trim.add_box(
                (cx, cy, 0.5 * (corner_z0 + corner_z1)),
                (16.0, 16.0, corner_z1 - corner_z0),
                bevel=0.9,
                rot90=True,
                local_uv=True,
            )

    # Horizontal sill beams capping stone plinth at Z = 46.6 .. 56.0 (flush outside walls, strictly between corner posts & jambs!)
    sill_z0, sill_z1 = PLINTH_TOP_Z - 1.4, PLINTH_TOP_Z + 8.0
    # -Y front sill (split cleanly around personnel door jambs)
    trim.add_bounds_box((-corner_in_x, -HALF_Y - 4.0, sill_z0), (DOOR_X0 - door_jamb_w, -HALF_Y, sill_z1), bevel=0.6)
    trim.add_bounds_box((DOOR_X1 + door_jamb_w, -HALF_Y - 4.0, sill_z0), (corner_in_x, -HALF_Y, sill_z1), bevel=0.6)
    # +Y back sill
    trim.add_bounds_box((-corner_in_x, HALF_Y, sill_z0), (corner_in_x, HALF_Y + 4.0, sill_z1), bevel=0.6)
    # -X and +X gable sills (proud 3.0u, strictly clear of open barn doors & between corner posts and bay jambs)
    for sx in (-1.0, 1.0):
        tx0 = -HALF_X - 3.0 if sx < 0 else HALF_X
        tx1 = -HALF_X if sx < 0 else HALF_X + 3.0
        trim.add_bounds_box((tx0, -corner_in_y, sill_z0), (tx1, -BAY_HALF_W - bay_jamb_w, sill_z1), bevel=0.5)
        trim.add_bounds_box((tx0, BAY_HALF_W + bay_jamb_w, sill_z0), (tx1, corner_in_y, sill_z1), bevel=0.5)

    # Continuous exterior eave plate beams along -Y and +Y (Z = 220.0 .. 230.6, strictly between corner posts)
    eave_z0, eave_z1 = WALL_TOP_Z - 12.0, WALL_TOP_Z - 1.4
    for sy in (-1.0, 1.0):
        ty0 = -HALF_Y - 4.5 if sy < 0 else HALF_Y
        ty1 = -HALF_Y if sy < 0 else HALF_Y + 4.5
        trim.add_bounds_box((-corner_in_x, ty0, eave_z0), (corner_in_x, ty1, eave_z1), bevel=0.6)

    # Intermediate structural posts & 45-deg knee braces on -Y and +Y long walls
    for sy in (-1.0, 1.0):
        ty0 = -HALF_Y - 4.0 if sy < 0 else HALF_Y
        ty1 = -HALF_Y if sy < 0 else HALF_Y + 4.0
        y_brace = sy * (HALF_Y + 0.8)  # depth 2.8 -> sy*(223.4..226.2), >=0.6u clear of wall (224), jambs (227), posts (228)
        # Intermediate vertical posts at x = -112, +112 (strictly between sill top and eave bottom)
        for px in BAY_POST_XS:
            trim.add_bounds_box(
                (px - 6.5, ty0, sill_z1),
                (px + 6.5, ty1, eave_z0),
                bevel=0.5,
                rot90=True,
                local_uv=True,
            )
            # Symmetric knee braces from post edge (Z=192) up to eave plate underside (Z=220)
            for dx in (-1.0, 1.0):
                trim.add_beam(
                    (px + dx * 6.5, y_brace, 192.0),
                    (px + dx * 32.0, y_brace, eave_z0),
                    width=8.0,
                    depth=2.8,
                    up_hint=(0.0, sy, 0.0),
                    bevel=0.0,
                )
        # Corner post knee braces inward along X
        for sx in (-1.0, 1.0):
            cx_edge = sx * corner_in_x
            trim.add_beam(
                (cx_edge, y_brace, 192.0),
                (cx_edge - sx * 28.0, y_brace, eave_z0),
                width=8.0,
                depth=2.8,
                up_hint=(0.0, sy, 0.0),
                bevel=0.0,
            )

    # Gable exterior framing on BOTH -X and +X ends
    for sx in (-1.0, 1.0):
        x_ext_a = -HALF_X - 4.5 if sx < 0 else HALF_X
        x_ext_b = -HALF_X if sx < 0 else HALF_X + 4.5
        x_brace = sx * (HALF_X + 1.5)  # depth 3.8 -> sx*(319.6..323.4), staggered from wall & jambs

        # Horizontal gable tie beam (girt) at Z = 224.0..235.0 (cleanly above bay header 212..224 & between corner posts!)
        girt_z0, girt_z1 = BAY_H + bay_hdr_h, WALL_TOP_Z + 3.0  # 224.0 .. 235.0
        trim.add_bounds_box(
            (x_ext_a, -corner_in_y, girt_z0),
            (x_ext_b, corner_in_y, girt_z1),
            bevel=0.6,
            local_uv=True,
        )

        # Heavy drive-through bay jamb posts (wrap wall thickness, Z = FLOOR_Z .. BAY_H = 4..212, proud 3.0u outside)
        for sy in (-1.0, 1.0):
            jy0 = sy * BAY_HALF_W
            jy1 = sy * (BAY_HALF_W + bay_jamb_w)
            jya, jyb = min(jy0, jy1), max(jy0, jy1)
            jxa = -HALF_X - 3.0 if sx < 0 else INNER_X - 3.0
            jxb = -INNER_X + 3.0 if sx < 0 else HALF_X + 3.0
            trim.add_bounds_box(
                (jxa, jya, FLOOR_Z),
                (jxb, jyb, BAY_H),
                bevel=0.7,
                rot90=True,
                local_uv=True,
            )
            # Exterior knee brace from corner post inward to gable tie beam underside
            trim.add_beam(
                (x_brace, sy * corner_in_y, 186.0),
                (x_brace, sy * (corner_in_y - 36.0), girt_z0),
                width=8.5,
                depth=3.8,
                up_hint=(sx, 0.0, 0.0),
                bevel=0.0,
            )
            # Exterior knee brace from bay jamb post outward to gable tie beam underside
            trim.add_beam(
                (x_brace, sy * (BAY_HALF_W + bay_jamb_w), 186.0),
                (x_brace, sy * (BAY_HALF_W + bay_jamb_w + 36.0), girt_z0),
                width=8.5,
                depth=3.8,
                up_hint=(sx, 0.0, 0.0),
                bevel=0.0,
            )
            # Subtle decorative top-corner chamfer braces inside bay portal (recessed cleanly inside wall thickness)
            trim.add_beam(
                (sx * (HALF_X - WALL_T * 0.5), sy * (BAY_HALF_W - 1.5), BAY_H - 18.0),
                (sx * (HALF_X - WALL_T * 0.5), sy * (BAY_HALF_W - 18.0), BAY_H - 1.5),
                width=7.0,
                depth=WALL_T - 2.0,
                up_hint=(sx, 0.0, 0.0),
                bevel=0.0,
            )

        # Heavy projecting drive-through bay header lintel beam (Z = BAY_H .. BAY_H + 12 = 212..224)
        hxa = -HALF_X - 3.5 if sx < 0 else INNER_X - 3.5
        hxb = -INNER_X + 3.5 if sx < 0 else HALF_X + 3.5
        trim.add_bounds_box(
            (hxa, -BAY_HALF_W - bay_jamb_w, BAY_H),
            (hxb, BAY_HALF_W + bay_jamb_w, BAY_H + bay_hdr_h),
            bevel=0.7,
            local_uv=True,
        )

        # Upper gable timber trusswork (collar beam, queen posts, apex king post, V-struts, hayloft hatch)
        collar_z0, collar_z1 = 331.0, 341.0
        collar_half_y = (RIDGE_Z - 8.0 - collar_z1) / TAN_P  # ~87u
        x_truss_a = -HALF_X - 5.0 if sx < 0 else HALF_X
        x_truss_b = -HALF_X if sx < 0 else HALF_X + 5.0
        # Horizontal collar beam
        trim.add_bounds_box(
            (x_truss_a, -collar_half_y, collar_z0),
            (x_truss_b, collar_half_y, collar_z1),
            bevel=0.0,
            local_uv=True,
        )
        # Twin vertical queen posts framing the gable center bay (y = +/-102.5, cleanly outside collar beam!)
        for sy in (-1.0, 1.0):
            qy = sy * (BAY_HALF_W + 6.5)
            qz_top = RIDGE_Z - 10.0 - abs(qy) * TAN_P
            if qz_top > girt_z1:
                trim.add_bounds_box(
                    (x_truss_a, qy - 5.0, girt_z1),
                    (x_truss_b, qy + 5.0, qz_top),
                    bevel=0.0,
                    rot90=True,
                    local_uv=True,
                )
        # Upper apex king post (starts cleanly ON TOP of collar beam z = 341.0)
        trim.add_bounds_box(
            (x_truss_a, -5.5, collar_z1),
            (x_truss_b, 5.5, RIDGE_Z - 10.0),
            bevel=0.0,
            rot90=True,
            local_uv=True,
        )
        # Apex V-struts (staggered in X: 319.4..324.2 -> >=0.6u clear of wall 320 and collar 325!)
        for sy in (-1.0, 1.0):
            trim.add_beam(
                (sx * (HALF_X + 1.8), sy * 5.5, collar_z1 + 1.0),
                (sx * (HALF_X + 1.8), sy * 48.0, RIDGE_Z - 12.0 - 48.0 * TAN_P),
                width=7.5,
                depth=4.8,
                up_hint=(sx, 0.0, 0.0),
                bevel=0.0,
            )

        # Decorative closed gable hayloft shutter hatch (y in [-32, +32], z in [256, 320])
        hatch_z0, hatch_z1 = 256.0, 320.0
        hatch_hw = 32.0
        # Recessed timber plank shutters (x = 320.0 .. 322.6)
        x_sh_a = -HALF_X - 2.6 if sx < 0 else HALF_X
        x_sh_b = -HALF_X if sx < 0 else HALF_X + 2.6
        floor.add_bounds_box(
            (x_sh_a, -hatch_hw, hatch_z0),
            (x_sh_b, hatch_hw, hatch_z1),
            bevel=0.0,
            tile_u=128.0,
            tile_v=256.0,
            rot90=True,
            local_uv=True,
        )
        # Hatch surround frame (sill, lintel, side jambs strictly between sill & lintel!)
        x_hf_a = -HALF_X - 6.0 if sx < 0 else HALF_X
        x_hf_b = -HALF_X if sx < 0 else HALF_X + 6.0
        trim.add_bounds_box((x_hf_a, -hatch_hw - 6.0, hatch_z0 - 6.0), (x_hf_b, hatch_hw + 6.0, hatch_z0), bevel=0.0)
        trim.add_bounds_box((x_hf_a, -hatch_hw - 7.0, hatch_z1), (x_hf_b, hatch_hw + 7.0, hatch_z1 + 7.0), bevel=0.0)
        x_hj_a = -HALF_X - 5.2 if sx < 0 else HALF_X
        x_hj_b = -HALF_X if sx < 0 else HALF_X + 5.2
        for sy in (-1.0, 1.0):
            jya, jyb = sorted((sy * hatch_hw, sy * (hatch_hw + 6.0)))
            trim.add_bounds_box(
                (x_hj_a, jya, hatch_z0),
                (x_hj_b, jyb, hatch_z1),
                bevel=0.0,
                rot90=True,
                local_uv=True,
            )
        # Center vertical seam strip + split horizontal shutter battens sitting cleanly ON TOP of shutter plank
        x_hb_a = -HALF_X - 4.4 if sx < 0 else HALF_X + 2.6
        x_hb_b = -HALF_X - 2.6 if sx < 0 else HALF_X + 4.4
        trim.add_bounds_box(
            (x_hb_a, -2.0, hatch_z0),
            (x_hb_b, 2.0, hatch_z1),
            bevel=0.0,
            rot90=True,
            local_uv=True,
        )
        for bz in (hatch_z0 + 14.0, hatch_z1 - 14.0):
            trim.add_bounds_box((x_hb_a, -hatch_hw, bz - 2.25), (x_hb_b, -2.0, bz + 2.25), bevel=0.0)
            trim.add_bounds_box((x_hb_a, 2.0, bz - 2.25), (x_hb_b, hatch_hw, bz + 2.25), bevel=0.0)

        # -------------------------------------------------------------------
        # Hinged OPEN double timber barn doors folded back against the walls!
        # Hinged at x = ±327.5, y = ±102.5, z = 6.0, 6 deg ajar -> strictly clear
        # of gable sill beams (±323), jambs (±323), corner posts (±212), and
        # strictly inside ±344 roof overhang!
        # -------------------------------------------------------------------
        door_w = 88.0
        door_h = 202.0
        door_t = 6.0
        if sx < 0.0:
            add_z_braced_door_leaf(
                floor,
                trim,
                hinge_pos=(-HALF_X - 7.5, -BAY_HALF_W - 6.5, FLOOR_Z + 2.0),
                width=door_w,
                height=door_h,
                thickness=door_t,
                yaw_deg=-96.0,
                z_braces=2,
            )
            add_z_braced_door_leaf(
                floor,
                trim,
                hinge_pos=(-HALF_X - 7.5, BAY_HALF_W + 6.5, FLOOR_Z + 2.0),
                width=door_w,
                height=door_h,
                thickness=door_t,
                yaw_deg=96.0,
                z_braces=2,
            )
        else:
            add_z_braced_door_leaf(
                floor,
                trim,
                hinge_pos=(HALF_X + 7.5, -BAY_HALF_W - 6.5, FLOOR_Z + 2.0),
                width=door_w,
                height=door_h,
                thickness=door_t,
                yaw_deg=-84.0,
                z_braces=2,
            )
            add_z_braced_door_leaf(
                floor,
                trim,
                hinge_pos=(HALF_X + 7.5, BAY_HALF_W + 6.5, FLOOR_Z + 2.0),
                width=door_w,
                height=door_h,
                thickness=door_t,
                yaw_deg=84.0,
                z_braces=2,
            )

    # -----------------------------------------------------------------------
    # 5. Personnel door trim & folded-open door leaf (-Y at x = -180, 80w x 112h)
    # -----------------------------------------------------------------------
    # Side jambs (wrapping wall thickness, Z = FLOOR_Z .. DOOR_H = 4..116)
    for jxa, jxb in ((DOOR_X0 - door_jamb_w, DOOR_X0), (DOOR_X1, DOOR_X1 + door_jamb_w)):
        trim.add_bounds_box(
            (jxa, -HALF_Y - 3.5, FLOOR_Z),
            (jxb, -INNER_Y + 3.5, DOOR_H),
            bevel=0.6,
            rot90=True,
            local_uv=True,
        )
    # Heavy projecting door lintel (Z = DOOR_H .. DOOR_H + 11 = 116..127, cleanly on top of jambs)
    trim.add_bounds_box(
        (DOOR_X0 - door_jamb_w, -HALF_Y - 4.0, DOOR_H),
        (DOOR_X1 + door_jamb_w, -INNER_Y + 4.0, DOOR_H + door_hdr_h),
        bevel=0.7,
        local_uv=True,
    )
    # Hinged open personnel door hinged on LEFT side (-224.5, -231.5, 6.0), swinging toward -X (yaw = -172 deg)
    # Reaches x ≈ -296, 100% clear of the -308 corner post, -112 bay post, and -228 sill beam!
    add_z_braced_door_leaf(
        floor,
        trim,
        hinge_pos=(DOOR_X0 - 4.5, -HALF_Y - 7.5, FLOOR_Z + 2.0),
        width=72.0,
        height=106.0,
        thickness=5.0,
        yaw_deg=-172.0,
        z_braces=1,
    )

    # -----------------------------------------------------------------------
    # 6. High hayloft window surrounds (open & clear for gameplay, zero overlap!)
    # -----------------------------------------------------------------------
    def add_window_frame(wx0: float, wx1: float, side_y: float) -> None:
        ya_in = -INNER_Y if side_y < 0 else INNER_Y
        ya_out = -HALF_Y if side_y < 0 else HALF_Y
        # Projecting sill (Z = WIN_Z0 - 7 .. WIN_Z0)
        sy0 = ya_out - 5.0 if side_y < 0 else ya_in - 3.5
        sy1 = ya_in + 3.5 if side_y < 0 else ya_out + 5.0
        trim.add_bounds_box(
            (wx0 - win_jamb_w, sy0, WIN_Z0 - win_sill_h),
            (wx1 + win_jamb_w, sy1, WIN_Z0),
            bevel=0.5,
            local_uv=True,
        )
        # Projecting lintel (Z = WIN_Z1 .. WIN_Z1 + 8)
        ly0 = ya_out - 4.5 if side_y < 0 else ya_in - 3.5
        ly1 = ya_in + 3.5 if side_y < 0 else ya_out + 4.5
        trim.add_bounds_box(
            (wx0 - win_jamb_w, ly0, WIN_Z1),
            (wx1 + win_jamb_w, ly1, WIN_Z1 + win_hdr_h),
            bevel=0.5,
            local_uv=True,
        )
        # Side jambs (strictly between sill top WIN_Z0 and lintel bottom WIN_Z1)
        jy0 = ya_out - 3.0 if side_y < 0 else ya_in - 3.0
        jy1 = ya_in + 3.0 if side_y < 0 else ya_out + 3.0
        for jxa, jxb in ((wx0 - win_jamb_w, wx0), (wx1, wx1 + win_jamb_w)):
            trim.add_bounds_box(
                (jxa, jy0, WIN_Z0),
                (jxb, jy1, WIN_Z1),
                bevel=0.4,
                rot90=True,
                local_uv=True,
            )

    add_window_frame(FRONT_WIN[0], FRONT_WIN[1], -1.0)
    for wx0, wx1 in BACK_WINS:
        add_window_frame(wx0, wx1, 1.0)

    # -----------------------------------------------------------------------
    # 7. Interior exposed timber roof trusses, purlins, & wall posts
    # -----------------------------------------------------------------------
    truss_tie_z = 228.0
    for tx in TRUSS_XS:
        # Horizontal tie beam across full interior span (Z = 223..233, clear of 212u bays)
        trim.add_box(
            (tx, 0.0, truss_tie_z),
            (10.0, 2.0 * INNER_Y, 10.0),
            bevel=0.0,
            local_uv=True,
        )
        # Central king post from tie beam top (233) up to ridge purlin bottom (RIDGE_Z - 21)
        king_z0 = truss_tie_z + 5.0
        king_z1 = RIDGE_Z - 21.0
        trim.add_box(
            (tx, 0.0, 0.5 * (king_z0 + king_z1)),
            (9.5, 9.5, king_z1 - king_z0),
            bevel=0.0,
            rot90=True,
            local_uv=True,
        )
        # Interior vertical wall posts + knee braces + principal rafters + struts
        for sy in (-1.0, 1.0):
            # Post along inner wall face (Z = 48..223, cleanly below tie beam bottom 223)
            trim.add_box(
                (tx, sy * (INNER_Y - 4.0), 0.5 * (PLINTH_TOP_Z + truss_tie_z - 5.0)),
                (10.0, 8.0, (truss_tie_z - 5.0) - PLINTH_TOP_Z),
                bevel=0.0,
                rot90=True,
                local_uv=True,
            )
            # Interior diagonal knee brace (depth 7.6 < 10.0 so zero coplanar faces with post/tie)
            trim.add_beam(
                (tx, sy * (INNER_Y - 8.0), 188.0),
                (tx, sy * (INNER_Y - 44.0), truss_tie_z - 5.0),
                width=8.0,
                depth=7.6,
                up_hint=(1.0, 0.0, 0.0),
                bevel=0.0,
            )
            # Sloped principal rafter stopping cleanly against king post at y = ±4.75
            rafter_z_eave = WALL_TOP_Z - 6.0
            rafter_z_peak = RIDGE_Z - 14.0
            y_r_top = sy * 4.75
            z_r_top = rafter_z_peak - 4.75 * TAN_P
            trim.add_beam(
                (tx, sy * (INNER_Y - 1.0), rafter_z_eave),
                (tx, y_r_top, z_r_top),
                width=9.0,
                depth=7.8,
                up_hint=(1.0, 0.0, 0.0),
                bevel=0.0,
            )
            # Diagonal strut from king post base up to mid-rafter (depth 6.4 < 7.8)
            mid_y = sy * (INNER_Y * 0.48)
            mid_z = rafter_z_peak - abs(mid_y) * TAN_P - 4.0
            trim.add_beam(
                (tx, sy * 4.75, king_z0 + 2.0),
                (tx, mid_y, mid_z),
                width=7.5,
                depth=6.4,
                up_hint=(1.0, 0.0, 0.0),
                bevel=0.0,
            )

    # Longitudinal interior purlins tying the roof trusses together
    # Ridge purlin (Z = RIDGE_Z - 21 .. RIDGE_Z - 11, sits cleanly on top of king posts)
    trim.add_box((0.0, 0.0, RIDGE_Z - 16.0), (2.0 * INNER_X, 10.0, 10.0), bevel=0.0, local_uv=True)
    # Mid-slope purlins tucked cleanly on top of principal rafters (offset upward toward roof underside)
    purlin_y = 112.0
    purlin_z = RIDGE_Z - 14.0 - purlin_y * TAN_P
    for sy in (-1.0, 1.0):
        trim.add_box(
            (0.0, sy * purlin_y, purlin_z - 7.0),
            (2.0 * INNER_X, 8.5, 8.5),
            rotation_deg=(sy * PITCH_DEG, 0.0, 0.0),
            bevel=0.0,
            local_uv=True,
        )

    # -----------------------------------------------------------------------
    # 8. 40-deg pitched shingle roof, ridge cap, bargeboards, fascia & rafters
    # -----------------------------------------------------------------------
    # Mitered roof slopes pulled 0.6u inside ±ROOF_HALF_X so ridge cap ends at ±344 never overlap!
    for sy in (-1.0, 1.0):
        roof.add_roof_slope(
            side=sy,
            x0=-ROOF_HALF_X + 0.6,
            x1=ROOF_HALF_X - 0.6,
            y_eave=ROOF_HALF_Y,
            z_eave=EAVE_Z,
            z_ridge=RIDGE_Z,
            thickness=ROOF_THICK,
            tile_u=128.0,
            tile_v=128.0,
        )

    # Beveled shingle ridge cap peaking cleanly at Z = 421.0u (exact 445u total height & ±344u X!)
    roof.add_prism_x(
        -ROOF_HALF_X,
        ROOF_HALF_X,
        [
            (-11.0, RIDGE_Z - 9.0),
            (11.0, RIDGE_Z - 9.0),
            (6.0, RIDGE_CAP_TOP_Z - 2.0),
            (0.0, RIDGE_CAP_TOP_Z),
            (-6.0, RIDGE_CAP_TOP_Z - 2.0),
        ],
        tile_u=128.0,
        tile_v=128.0,
    )

    # Dark timber gable bargeboards tucked strictly UNDER roof underside and inside ±342.6 X (ZERO overlap!)
    barge_depth = 10.0
    barge_y_end = ROOF_HALF_Y - 12.0
    barge_y_top = 16.5
    for sx in (-1.0, 1.0):
        bx = sx * (ROOF_HALF_X - 4.4)  # width 6.0 -> 336.6..342.6 (0.8u inside roof end 343.4!)
        for sy in (-1.0, 1.0):
            normal = Vector((0.0, sy * SIN_P, COS_P)).normalized()
            # Centerline sits ROOF_THICK + 0.5*barge_depth = 15.0u below outer roof plane (top abuts roof underside!)
            p_eave = Vector((bx, sy * barge_y_end, RIDGE_Z - barge_y_end * TAN_P)) - normal * (ROOF_THICK + 0.5 * barge_depth)
            p_peak = Vector((bx, sy * barge_y_top, RIDGE_Z - barge_y_top * TAN_P)) - normal * (ROOF_THICK + 0.5 * barge_depth)
            trim.add_beam(p_eave, p_peak, width=6.0, depth=barge_depth, up_hint=(0.0, 0.0, 1.0), bevel=0.0)

    # Eave fascia boards along -Y and +Y roof edges (X inside ±342.6, outer Y exact at ±248.0u)
    for sy in (-1.0, 1.0):
        trim.add_box(
            (0.0, sy * (ROOF_HALF_Y - 2.0), EAVE_Z - 8.5),
            (2.0 * (ROOF_HALF_X - 1.4), 4.0, 10.0),
            bevel=0.0,
            local_uv=True,
        )

    # Exposed timber rafter tails under the 24u eaves (10 evenly spaced pairs, cleanly outside wall face)
    for i in range(10):
        rx = -306.0 + i * 68.0
        for sy in (-1.0, 1.0):
            p0 = (rx, sy * (HALF_Y + 3.0), WALL_TOP_Z - 14.5)
            p1 = (rx, sy * (ROOF_HALF_Y - 5.0), EAVE_Z - 11.0)
            trim.add_beam(p0, p1, width=6.5, depth=7.5, up_hint=(0.0, 0.0, 1.0), bevel=0.0)

    # -----------------------------------------------------------------------
    # 8b. Fightable interior: hay lofts, stair, ladder, stalls & bale cover
    # -----------------------------------------------------------------------
    build_hay_lofts(trim, floor, wall, hay)

    # Finalize the 6 single-material render meshes
    wall.finalize()
    trim.finalize()
    floor.finalize()
    plinth.finalize()
    roof.finalize()
    hay.finalize()

    # -----------------------------------------------------------------------
    # 9. Convex `col_*` collision hulls (players & trucks pass cleanly through!)
    # -----------------------------------------------------------------------
    def col_bounds(label: str, surface: str, lo: Sequence[float], hi: Sequence[float]) -> None:
        cx = 0.5 * (lo[0] + hi[0])
        cy = 0.5 * (lo[1] + hi[1])
        cz = 0.5 * (lo[2] + hi[2])
        sx = abs(hi[0] - lo[0])
        sy = abs(hi[1] - lo[1])
        sz = abs(hi[2] - lo[2])
        prop_lib.add_col_box(label, (cx, cy, cz), (sx, sy, sz), surface=surface)

    # Floor + sunk plinth foundation slab (Z = -24 .. 0)
    col_bounds("floor", "wood", (-HALF_X, -HALF_Y, SINK_Z), (HALF_X, HALF_Y, FLOOR_Z))

    # -Y front wall (y in [-224, -208], z in [0, 232]), split around door & window
    col_bounds("front_w", "wood", (-HALF_X, -HALF_Y, FLOOR_Z), (DOOR_X0, -INNER_Y, WALL_TOP_Z))
    col_bounds("front_door_hdr", "wood", (DOOR_X0, -HALF_Y, DOOR_H), (DOOR_X1, -INNER_Y, WALL_TOP_Z))
    col_bounds("front_mid", "wood", (DOOR_X1, -HALF_Y, FLOOR_Z), (FRONT_WIN[0], -INNER_Y, WALL_TOP_Z))
    col_bounds("front_win_lo", "wood", (FRONT_WIN[0], -HALF_Y, FLOOR_Z), (FRONT_WIN[1], -INNER_Y, WIN_Z0))
    col_bounds("front_win_hi", "wood", (FRONT_WIN[0], -HALF_Y, WIN_Z1), (FRONT_WIN[1], -INNER_Y, WALL_TOP_Z))
    col_bounds("front_e", "wood", (FRONT_WIN[1], -HALF_Y, FLOOR_Z), (HALF_X, -INNER_Y, WALL_TOP_Z))

    # +Y back wall (y in [+208, +224], z in [0, 232]), split around 2 windows
    col_bounds("back_w", "wood", (-HALF_X, INNER_Y, FLOOR_Z), (BACK_WINS[0][0], HALF_Y, WALL_TOP_Z))
    col_bounds("back_win1_lo", "wood", (BACK_WINS[0][0], INNER_Y, FLOOR_Z), (BACK_WINS[0][1], HALF_Y, WIN_Z0))
    col_bounds("back_win1_hi", "wood", (BACK_WINS[0][0], INNER_Y, WIN_Z1), (BACK_WINS[0][1], HALF_Y, WALL_TOP_Z))
    col_bounds("back_mid", "wood", (BACK_WINS[0][1], INNER_Y, FLOOR_Z), (BACK_WINS[1][0], HALF_Y, WALL_TOP_Z))
    col_bounds("back_win2_lo", "wood", (BACK_WINS[1][0], INNER_Y, FLOOR_Z), (BACK_WINS[1][1], HALF_Y, WIN_Z0))
    col_bounds("back_win2_hi", "wood", (BACK_WINS[1][0], INNER_Y, WIN_Z1), (BACK_WINS[1][1], HALF_Y, WALL_TOP_Z))
    col_bounds("back_e", "wood", (BACK_WINS[1][1], INNER_Y, FLOOR_Z), (HALF_X, HALF_Y, WALL_TOP_Z))

    # -X west gable wall (x in [-320, -304], y in [-208, +208]), split around 192x208 drive-through bay
    col_bounds("west_s", "wood", (-HALF_X, -INNER_Y, FLOOR_Z), (-INNER_X, -BAY_HALF_W, WALL_TOP_Z))
    col_bounds("west_n", "wood", (-HALF_X, BAY_HALF_W, FLOOR_Z), (-INNER_X, INNER_Y, WALL_TOP_Z))
    col_bounds("west_hdr", "wood", (-HALF_X, -BAY_HALF_W, BAY_H), (-INNER_X, BAY_HALF_W, WALL_TOP_Z))

    # +X east gable wall (x in [+304, +320], y in [-208, +208]), split around 192x208 drive-through bay
    col_bounds("east_s", "wood", (INNER_X, -INNER_Y, FLOOR_Z), (HALF_X, -BAY_HALF_W, WALL_TOP_Z))
    col_bounds("east_n", "wood", (INNER_X, BAY_HALF_W, FLOOR_Z), (HALF_X, INNER_Y, WALL_TOP_Z))
    col_bounds("east_hdr", "wood", (INNER_X, -BAY_HALF_W, BAY_H), (HALF_X, BAY_HALF_W, WALL_TOP_Z))

    # Convex stone approach ramp collision hulls at -X and +X drive-through bays (8 verts each)
    west_ramp_pts = [
        (-ramp_out, -BAY_HALF_W, SINK_Z),
        (-HALF_X, -BAY_HALF_W, SINK_Z),
        (-HALF_X, -BAY_HALF_W, FLOOR_Z),
        (-ramp_out, -BAY_HALF_W, 0.5),
        (-ramp_out, BAY_HALF_W, SINK_Z),
        (-HALF_X, BAY_HALF_W, SINK_Z),
        (-HALF_X, BAY_HALF_W, FLOOR_Z),
        (-ramp_out, BAY_HALF_W, 0.5),
    ]
    prop_lib.add_col_hull("ramp_west", west_ramp_pts, surface="")
    east_ramp_pts = [
        (HALF_X, -BAY_HALF_W, SINK_Z),
        (ramp_out, -BAY_HALF_W, SINK_Z),
        (ramp_out, -BAY_HALF_W, 0.5),
        (HALF_X, -BAY_HALF_W, FLOOR_Z),
        (HALF_X, BAY_HALF_W, SINK_Z),
        (ramp_out, BAY_HALF_W, SINK_Z),
        (ramp_out, BAY_HALF_W, 0.5),
        (HALF_X, BAY_HALF_W, FLOOR_Z),
    ]
    prop_lib.add_col_hull("ramp_east", east_ramp_pts, surface="")

    # Roof & attic triangular prism (6 unique vertices, base at Z = 224u -> 12u clear above 212u bay!)
    attic_base_z = WALL_TOP_Z - 8.0
    attic_half_y = ROOF_HALF_Y - max(0.0, attic_base_z - EAVE_Z) / TAN_P
    attic_pts = [
        (-ROOF_HALF_X, -attic_half_y, attic_base_z),
        (-ROOF_HALF_X, attic_half_y, attic_base_z),
        (-ROOF_HALF_X, 0.0, RIDGE_Z),
        (ROOF_HALF_X, -attic_half_y, attic_base_z),
        (ROOF_HALF_X, attic_half_y, attic_base_z),
        (ROOF_HALF_X, 0.0, RIDGE_Z),
    ]
    prop_lib.add_col_hull("attic", attic_pts, surface="roof")

    # Hay lofts, stair ramp, ladder, stalls and bale stacks
    add_hay_loft_collision()


# ---------------------------------------------------------------------------
# LOD1: Closed exterior barn shell (~25-30% tris, ZERO col_* nodes)
# ---------------------------------------------------------------------------
def build_lod1(mats: dict[str, bpy.types.Material]) -> None:
    wall = MaterialMeshAccumulator("barn_lod1_wall", mats["wall"])
    trim = MaterialMeshAccumulator("barn_lod1_trim", mats["trim"])
    plinth = MaterialMeshAccumulator("barn_lod1_plinth", mats["plinth"])
    roof = MaterialMeshAccumulator("barn_lod1_roof", mats["roof"])

    # Closed stone plinth base block (Z = -24 .. 48u)
    plinth.add_bounds_box(
        (-HALF_X - 2.0, -HALF_Y - 2.0, SINK_Z),
        (HALF_X + 2.0, HALF_Y + 2.0, PLINTH_TOP_Z),
        tile_u=96.0,
        tile_v=96.0,
    )

    # Closed timber main body box (Z = 48 .. 232u)
    wall.add_bounds_box(
        (-HALF_X, -HALF_Y, PLINTH_TOP_Z),
        (HALF_X, HALF_Y, WALL_TOP_Z),
        tile_u=128.0,
        tile_v=256.0,
        z_origin=PLINTH_TOP_Z,
    )

    # Gable triangular attic prism (starts cleanly at Z = WALL_TOP_Z with ZERO overlap!)
    wall.add_prism_x(
        -HALF_X,
        HALF_X,
        [(-HALF_Y, WALL_TOP_Z), (HALF_Y, WALL_TOP_Z), (0.0, RIDGE_Z - 6.0)],
        tile_u=128.0,
        tile_v=256.0,
        z_origin=WALL_TOP_Z - 64.0,
    )

    # Primary exterior timber framing matching LOD0 cleanly with zero coplanar overlaps
    corner_in_x = HALF_X - 12.0
    corner_in_y = HALF_Y - 12.0
    corner_z0 = PLINTH_TOP_Z - 2.0
    corner_z1 = WALL_TOP_Z - 0.6
    sill_z0, sill_z1 = PLINTH_TOP_Z - 1.4, PLINTH_TOP_Z + 8.0
    eave_z0, eave_z1 = WALL_TOP_Z - 12.0, WALL_TOP_Z - 1.4

    # 4 corner posts
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            trim.add_box(
                (sx * (HALF_X - 4.0), sy * (HALF_Y - 4.0), 0.5 * (corner_z0 + corner_z1)),
                (16.0, 16.0, corner_z1 - corner_z0),
                rot90=True,
                local_uv=True,
            )

    # Sill beams, eave beams, intermediate bay posts & knee braces along -Y and +Y
    for sy in (-1.0, 1.0):
        ty0 = -HALF_Y - 4.0 if sy < 0 else HALF_Y
        ty1 = -HALF_Y if sy < 0 else HALF_Y + 4.0
        if sy < 0:
            # Split -Y sill cleanly around visual personnel door patch
            trim.add_bounds_box((-corner_in_x, ty0, sill_z0), (DOOR_X0, ty1, sill_z1), local_uv=True)
            trim.add_bounds_box((DOOR_X1, ty0, sill_z0), (corner_in_x, ty1, sill_z1), local_uv=True)
        else:
            trim.add_bounds_box((-corner_in_x, ty0, sill_z0), (corner_in_x, ty1, sill_z1), local_uv=True)
        # Eave beam
        trim.add_bounds_box((-corner_in_x, ty0, eave_z0), (corner_in_x, ty1, eave_z1), local_uv=True)
        # Intermediate bay posts & knee braces
        y_brace = sy * (HALF_Y + 1.3)  # depth 3.8 -> sy*(223.4..227.2), >=0.6u clear of wall/posts/windows
        for px in BAY_POST_XS:
            trim.add_bounds_box((px - 6.0, ty0, sill_z1), (px + 6.0, ty1, eave_z0), rot90=True, local_uv=True)
            for dx in (-1.0, 1.0):
                trim.add_beam(
                    (px + dx * 6.0, y_brace, 188.0),
                    (px + dx * 32.0, y_brace, eave_z0),
                    width=8.0,
                    depth=3.8,
                    up_hint=(0.0, sy, 0.0),
                    bevel=0.0,
                )

    # Gable tie beams, bay jambs, closed bay shadows, simplified open barn doors & upper gable framing
    collar_z0, collar_z1 = 331.0, 341.0
    collar_half_y = (RIDGE_Z - 8.0 - collar_z1) / TAN_P
    girt_z0, girt_z1 = BAY_H + 12.0, WALL_TOP_Z + 3.0
    for sx in (-1.0, 1.0):
        x_ext_a = -HALF_X - 4.5 if sx < 0 else HALF_X
        x_ext_b = -HALF_X if sx < 0 else HALF_X + 4.5
        trim.add_bounds_box((x_ext_a, -corner_in_y, girt_z0), (x_ext_b, corner_in_y, girt_z1), local_uv=True)
        # Closed bay visual recess block (strictly proud of plinth ±322, inside jambs ±96 and below header 212)
        x_sh_a = -HALF_X - 2.6 if sx < 0 else HALF_X + 2.0
        x_sh_b = -HALF_X - 2.0 if sx < 0 else HALF_X + 2.6
        trim.add_bounds_box((x_sh_a, -BAY_HALF_W, FLOOR_Z), (x_sh_b, BAY_HALF_W, BAY_H), local_uv=True)
        # Header lintel & jambs cleanly abutting each other
        x_hdr_a = -HALF_X - 4.0 if sx < 0 else HALF_X
        x_hdr_b = -HALF_X if sx < 0 else HALF_X + 4.0
        trim.add_bounds_box((x_hdr_a, -BAY_HALF_W - 12.0, BAY_H), (x_hdr_b, BAY_HALF_W + 12.0, girt_z0), local_uv=True)
        for sy in (-1.0, 1.0):
            jya, jyb = sorted((sy * BAY_HALF_W, sy * (BAY_HALF_W + 12.0)))
            trim.add_bounds_box((x_hdr_a, jya, FLOOR_Z), (x_hdr_b, jyb, BAY_H), rot90=True, local_uv=True)
            # Simplified folded-open barn door panels (clear of gable wall & jambs)
            dya, dyb = sorted((sy * (BAY_HALF_W + 14.0), sy * (BAY_HALF_W + 102.0)))
            dxa = -HALF_X - 12.0 if sx < 0 else HALF_X + 6.0
            dxb = -HALF_X - 6.0 if sx < 0 else HALF_X + 12.0
            trim.add_bounds_box((dxa, dya, FLOOR_Z + 2.0), (dxb, dyb, BAY_H - 4.0), local_uv=True)
        # Collar beam, apex king post (above collar), V-struts (staggered in X) & hayloft hatch silhouette
        trim.add_bounds_box((x_ext_a, -collar_half_y, collar_z0), (x_ext_b, collar_half_y, collar_z1), local_uv=True)
        trim.add_bounds_box((x_ext_a, -5.0, collar_z1), (x_ext_b, 5.0, RIDGE_Z - 10.0), rot90=True, local_uv=True)
        for sy in (-1.0, 1.0):
            trim.add_beam(
                (sx * (HALF_X + 1.5), sy * 5.0, collar_z1 + 1.0),
                (sx * (HALF_X + 1.5), sy * 48.0, RIDGE_Z - 12.0 - 48.0 * TAN_P),
                width=7.0,
                depth=4.2,
                up_hint=(sx, 0.0, 0.0),
                bevel=0.0,
            )
        trim.add_bounds_box((x_ext_a, -34.0, 254.0), (x_ext_b, 34.0, 322.0), local_uv=True)

    # Visual door & window shadow patches on -Y / +Y so distant facade matches LOD0 cleanly
    trim.add_bounds_box((DOOR_X0, -HALF_Y - 3.0, FLOOR_Z), (DOOR_X1, -HALF_Y - 2.0, DOOR_H), local_uv=True)
    trim.add_bounds_box((FRONT_WIN[0] - 4.0, -HALF_Y - 1.8, WIN_Z0 - 4.0), (FRONT_WIN[1] + 4.0, -HALF_Y, WIN_Z1 + 4.0), local_uv=True)
    for wx0, wx1 in BACK_WINS:
        trim.add_bounds_box((wx0 - 4.0, HALF_Y, WIN_Z0 - 4.0), (wx1 + 4.0, HALF_Y + 1.8, WIN_Z1 + 4.0), local_uv=True)

    # Sloped shingle roof slabs (mitered at Y = 0, pulled 0.6u inside ridge cap X = ±344)
    for sy in (-1.0, 1.0):
        roof.add_roof_slope(
            side=sy,
            x0=-ROOF_HALF_X + 0.6,
            x1=ROOF_HALF_X - 0.6,
            y_eave=ROOF_HALF_Y,
            z_eave=EAVE_Z,
            z_ridge=RIDGE_Z,
            thickness=ROOF_THICK,
            tile_u=128.0,
            tile_v=128.0,
        )

    # Bargeboards tucked cleanly UNDER roof underside and inside ±342.6 X (ZERO overlap!)
    barge_depth = 10.0
    barge_y_end = ROOF_HALF_Y - 12.0
    barge_y_top = 16.5
    for sx in (-1.0, 1.0):
        bx = sx * (ROOF_HALF_X - 4.4)
        for sy in (-1.0, 1.0):
            normal = Vector((0.0, sy * SIN_P, COS_P)).normalized()
            p_eave = Vector((bx, sy * barge_y_end, RIDGE_Z - barge_y_end * TAN_P)) - normal * (ROOF_THICK + 0.5 * barge_depth)
            p_peak = Vector((bx, sy * barge_y_top, RIDGE_Z - barge_y_top * TAN_P)) - normal * (ROOF_THICK + 0.5 * barge_depth)
            trim.add_beam(p_eave, p_peak, width=6.0, depth=barge_depth, up_hint=(0.0, 0.0, 1.0), bevel=0.0)
    for sy in (-1.0, 1.0):
        trim.add_box(
            (0.0, sy * (ROOF_HALF_Y - 2.0), EAVE_Z - 8.5),
            (2.0 * (ROOF_HALF_X - 1.4), 4.0, 10.0),
            local_uv=True,
        )

    # Simple ridge cap (exact Z = 421.0 peak & ±344.0 X)
    roof.add_prism_x(
        -ROOF_HALF_X,
        ROOF_HALF_X,
        [(-10.0, RIDGE_Z - 8.0), (10.0, RIDGE_Z - 8.0), (0.0, RIDGE_CAP_TOP_Z)],
        tile_u=128.0,
        tile_v=128.0,
    )

    wall.finalize()
    trim.finalize()
    plinth.finalize()
    roof.finalize()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0
    prop_lib.reset_scene()
    mats0 = make_materials(preview_manifest)
    build_lod0(mats0)

    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )

    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build LOD1 (closed exterior shell, ZERO col_* nodes)
    prop_lib.reset_scene()
    mats1 = make_materials(preview_manifest)
    build_lod1(mats1)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
