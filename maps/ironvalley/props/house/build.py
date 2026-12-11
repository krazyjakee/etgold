#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: house.

Authentic WWII 2-storey enterable Central European half-timbered village house
(Fachwerkhaus) in id Tech 3 Z-up coordinates (32 units = 1 m, ground at Z = 0,
forward axis -Y, roof ridge along X, stone plinth sunk to Z = -24u).

Drop-in compatible with `crates/etgold-modkit/src/showcase/props.rs` (`house_spec`):
- Outer walls: 448 x 352u (X: -224..+224, Y: -176..+176, wall_t = 16u)
- Roof eaves:  496 x 400u (X: -248..+248, Y: -200..+200)
- Height:      455u above ground (chimney top at Z = 455, plinth Z = -24..0)
- Storeys:     Ground floor Z = 0..160u, upper slab Z = 144..160u,
               Second storey Z = 160..304u, 38-deg pitched gable roof above Z = 304u
- Openings:    Front (-Y) door at x=0 (80w x 112h) + flanking windows at x=+-130 (64w)
               + 3 upper windows; Rear (+Y) door at x=+130 + 2 upper windows;
               Left (-X) windows at y=0; Right (+X) windows at y=-40.
- Interior:    Wooden staircase (10 steps, 15.6u rise x 20u run, 72u bottom landing) +
               walkable convex `col_wood_stairs` ramp hull + upper stairwell balustrade.
               Ground floor: west parlour | east kitchen (partition x = -76..-68, door
               y = -68..20) + waist-high stone hearth at x = 176..208, y = 24..96.
               Upper floor: room A (front-west), room C (front-east, walls x = 76..84 and
               y = 0..8 with doors y = -124..-36 and x = 92..180), landing B (rear-east).
- Palette:     Concept-art cream plaster (`egypt_walls_sd/stucco02`), dark timber Fachwerk,
               castle_c17 stone plinth + quoins, original red clay-tile roof (`_shared/`).

Usage:
    blender --background --python maps/ironvalley/props/house/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/house/textures.json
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
HALF_X = 224.0          # Outer walls X: -224 .. +224 (448u)
HALF_Y = 176.0          # Outer walls Y: -176 .. +176 (352u)
WALL_T = 16.0           # Perimeter wall thickness
OVERHANG = 24.0         # Roof eaves overhang -> 496 x 400u footprint

IX0, IX1 = -HALF_X + WALL_T, HALF_X - WALL_T   # -208 .. +208 (416u interior X)
IY0, IY1 = -HALF_Y + WALL_T, HALF_Y - WALL_T   # -160 .. +160 (320u interior Y)

SINK_Z = -24.0          # Foundation plinth underside
FLOOR0_Z = 4.0          # Ground floor walking surface (raised 4u above ground to prevent terrain Z-fighting)
SLAB_T = 16.0           # Upper floor structural thickness
FLOOR1_Z = 160.0        # Second storey walking surface (slab Z = 144..160)
WALL_TOP_Z = 304.0      # Second storey wall top (clear height = 144u)
CEIL_Z = 296.0          # Second storey ceiling underside

PITCH_DEG = 38.0
PITCH_RAD = math.radians(PITCH_DEG)
TAN_PITCH = math.tan(PITCH_RAD)
SIN_PITCH = math.sin(PITCH_RAD)
COS_PITCH = math.cos(PITCH_RAD)

RIDGE_Z = WALL_TOP_Z + HALF_Y * TAN_PITCH       # ~441.51u
EAVE_Z = WALL_TOP_Z - OVERHANG * TAN_PITCH      # ~285.25u

CHIMNEY_X = 150.0
CHIMNEY_Y = 60.0
CHIMNEY_HALF = 21.0
CHIMNEY_TOP_Z = 455.0

# Staircase along rear (+Y) interior wall
STAIR_W = 72.0
STAIR_SY0 = IY1 - STAIR_W                       # +88.0
STAIR_SY1 = IY1                                 # +160.0
STAIR_STEPS = 10
STAIR_RISE = (FLOOR1_Z - FLOOR0_Z) / STAIR_STEPS  # 15.6u (<= 16u)
STAIR_RUN = 20.0                                # 10 * 20 = 200u run (slope ~38 deg, walkable)
STAIR_SX0 = IX0 + 72.0                          # -136.0 (72u bottom landing, 66.5u clear to newel)
STAIR_SX1 = STAIR_SX0 + STAIR_STEPS * STAIR_RUN # +64.0 (26u clear of rear door at x=+90..+170)

# Stairwell hole in upper floor slab
HOLE_X0 = STAIR_SX0 + 16.0                      # -120.0 (>= 83u standing headroom under slab)
HOLE_X1 = STAIR_SX1                             # +64.0
HOLE_Y0 = STAIR_SY0 - 2.0                       # +86.0 (aligned with ground_mid north face)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


class MaterialMeshAccumulator:
    """Accumulates procedural geometry into a single BMesh per material to keep draw calls minimal."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _merge_tmp(
        self,
        tmp: bmesh.BMesh,
        uv_func,
    ) -> None:
        tmp.verts.ensure_lookup_table()
        vert_map = [self.bm.verts.new(v.co) for v in tmp.verts]
        new_faces: list[bmesh.types.BMFace] = []
        for f in tmp.faces:
            try:
                nf = self.bm.faces.new([vert_map[v.index] for v in f.verts])
                new_faces.append(nf)
            except ValueError:
                pass
        for nf in new_faces:
            nf.normal_update()
            uv_func(nf)
        tmp.free()

    def _box_uv(
        self,
        face: bmesh.types.BMFace,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        scale_u: float = 1.0,
        scale_v: float = 1.0,
    ) -> None:
        inv = 1.0 / max(1e-4, float(units_per_tile))
        ou, ov = uv_offset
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
            loop[self.uv_layer].uv = (u * scale_u + ou, v * scale_v + ov)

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
        scale_u: float = 1.0,
        scale_v: float = 1.0,
    ) -> None:
        xa, xb = min(x0, x1), max(x0, x1)
        ya, yb = min(y0, y1), max(y0, y1)
        za, zb = min(z0, z1), max(z0, z1)
        sx, sy, sz = xb - xa, yb - ya, zb - za
        if sx < 1e-3 or sy < 1e-3 or sz < 1e-3:
            return
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((sx, sy, sz, 1.0)), verts=tmp.verts)
        if bevel_width > 0.0:
            bw = min(float(bevel_width), sx * 0.35, sy * 0.35, sz * 0.35)
            if bw > 0.05:
                bmesh.ops.bevel(
                    tmp,
                    geom=list(tmp.edges),
                    offset=bw,
                    segments=int(bevel_segments),
                    affect="EDGES",
                    clamp_overlap=True,
                )
        bmesh.ops.transform(
            tmp,
            matrix=Matrix.Translation((0.5 * (xa + xb), 0.5 * (ya + yb), 0.5 * (za + zb))),
            verts=tmp.verts,
        )
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        self._merge_tmp(
            tmp,
            lambda f: self._box_uv(
                f,
                units_per_tile=units_per_tile,
                uv_offset=uv_offset,
                rot90=rot90,
                scale_u=scale_u,
                scale_v=scale_v,
            ),
        )

    def add_oriented_box(
        self,
        center: Sequence[float],
        axis_u: Sequence[float],
        axis_v: Sequence[float],
        axis_w: Sequence[float],
        size_uvw: Sequence[float],
        *,
        bevel_width: float = 0.0,
        units_per_tile: float = 128.0,
        uv_mode: str = "local_uv",
    ) -> None:
        """Create a box aligned to an orthonormal frame (axis_u, axis_v, axis_w) with local-aligned UVs.

        `uv_mode`:
          - "local_uv": project along local (u, v) for roof/beam alignment (U along axis_u, V along axis_v)
          - "beam_v": wood grain along axis_u mapped onto texture V (ideal for wood_c01 vertical grain)
        """
        su, sv, sw = float(size_uvw[0]), float(size_uvw[1]), float(size_uvw[2])
        if su < 1e-3 or sv < 1e-3 or sw < 1e-3:
            return
        u_dir = Vector(axis_u).normalized()
        v_dir = Vector(axis_v).normalized()
        w_dir = Vector(axis_w).normalized()
        if u_dir.cross(v_dir).dot(w_dir) < 0.0:
            w_dir = -w_dir

        rot = Matrix(
            (
                (u_dir.x, v_dir.x, w_dir.x, 0.0),
                (u_dir.y, v_dir.y, w_dir.y, 0.0),
                (u_dir.z, v_dir.z, w_dir.z, 0.0),
                (0.0, 0.0, 0.0, 1.0),
            )
        )
        origin = Vector(center)
        xform = Matrix.Translation(origin) @ rot

        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((su, sv, sw, 1.0)), verts=tmp.verts)
        if bevel_width > 0.0:
            bw = min(float(bevel_width), su * 0.3, sv * 0.3, sw * 0.3)
            if bw > 0.05:
                bmesh.ops.bevel(
                    tmp,
                    geom=list(tmp.edges),
                    offset=bw,
                    segments=1,
                    affect="EDGES",
                    clamp_overlap=True,
                )
        bmesh.ops.transform(tmp, matrix=xform, verts=tmp.verts)
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)

        inv = 1.0 / max(1e-4, float(units_per_tile))

        def uv_fn(face: bmesh.types.BMFace) -> None:
            n = face.normal
            du = abs(n.dot(u_dir))
            dv = abs(n.dot(v_dir))
            dw = abs(n.dot(w_dir))
            for loop in face.loops:
                rel = loop.vert.co - origin
                lu = rel.dot(u_dir) * inv
                lv = rel.dot(v_dir) * inv
                lw = rel.dot(w_dir) * inv
                if uv_mode == "beam_v":
                    # Map beam length (lu) to V so vertical wood_c01 grain runs along the beam
                    if dw >= dv and dw >= du:
                        loop[self.uv_layer].uv = (lv, lu)
                    elif dv >= du:
                        loop[self.uv_layer].uv = (lw, lu)
                    else:
                        loop[self.uv_layer].uv = (lv, lw)
                else:
                    # Roof / panel mode: U along axis_u, V along axis_v
                    if dw >= dv and dw >= du:
                        loop[self.uv_layer].uv = (lu, lv)
                    elif dv >= du:
                        loop[self.uv_layer].uv = (lu, lw)
                    else:
                        loop[self.uv_layer].uv = (lv, lw)

        self._merge_tmp(tmp, uv_fn)

    def add_beam(
        self,
        p0: Sequence[float],
        p1: Sequence[float],
        width: float,
        depth: float,
        normal_hint: Sequence[float],
        *,
        bevel_width: float = 0.8,
        units_per_tile: float = 96.0,
    ) -> None:
        """Create a timber beam from p0 to p1 with grain (V) aligned along the beam axis."""
        a = Vector(p0)
        b = Vector(p1)
        delta = b - a
        length = delta.length
        if length < 0.5:
            return
        u_dir = delta.normalized()
        w_dir = Vector(normal_hint).normalized()
        # Orthogonalize w_dir against u_dir
        w_dir = (w_dir - u_dir * w_dir.dot(u_dir)).normalized()
        v_dir = w_dir.cross(u_dir).normalized()
        center = 0.5 * (a + b)
        self.add_oriented_box(
            center,
            u_dir,
            v_dir,
            w_dir,
            (length, width, depth),
            bevel_width=bevel_width,
            units_per_tile=units_per_tile,
            uv_mode="beam_v",
        )

    def add_gable_prism_x(
        self,
        x0: float,
        x1: float,
        y_half: float,
        z_base: float,
        z_peak: float,
        *,
        units_per_tile: float = 128.0,
    ) -> None:
        """Create an extruded triangular gable prism spanning [x0, x1] in X."""
        tmp = bmesh.new()
        v0 = tmp.verts.new((x0, -y_half, z_base))
        v1 = tmp.verts.new((x0, y_half, z_base))
        v2 = tmp.verts.new((x0, 0.0, z_peak))
        v3 = tmp.verts.new((x1, -y_half, z_base))
        v4 = tmp.verts.new((x1, y_half, z_base))
        v5 = tmp.verts.new((x1, 0.0, z_peak))
        tmp.faces.new((v0, v2, v1))
        tmp.faces.new((v3, v4, v5))
        tmp.faces.new((v0, v1, v4, v3))
        tmp.faces.new((v1, v2, v5, v4))
        tmp.faces.new((v2, v0, v3, v5))
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        self._merge_tmp(tmp, lambda f: self._box_uv(f, units_per_tile=units_per_tile))

    def add_mitered_roof_slope_x(
        self,
        x0: float,
        x1: float,
        side: float,
        y_eave: float,
        z_eave: float,
        z_ridge: float,
        thickness: float,
        *,
        units_per_tile: float = 128.0,
    ) -> None:
        """Create one roof slope prism extruded along X, cleanly mitered at Y = 0 so slopes never overlap.

        Tile courses run along X (U) and V decreases down-slope so the clay tiles' exposed lower
        edges face the eaves."""
        z_ridge_bot = z_ridge - thickness / COS_PITCH
        y_eave_out = side * y_eave
        y_eave_bot = side * (y_eave - thickness * SIN_PITCH)
        z_eave_bot = z_eave - thickness * COS_PITCH

        # Cross-section in (y, z)
        prof = [
            (0.0, z_ridge),
            (y_eave_out, z_eave),
            (y_eave_bot, z_eave_bot),
            (0.0, z_ridge_bot),
        ]
        xa, xb = min(x0, x1), max(x0, x1)
        tmp = bmesh.new()
        va = [tmp.verts.new((xa, py, pz)) for py, pz in prof]
        vb = [tmp.verts.new((xb, py, pz)) for py, pz in prof]
        tmp.faces.new(list(reversed(va)))
        tmp.faces.new(vb)
        for i in range(4):
            j = (i + 1) % 4
            tmp.faces.new((va[i], va[j], vb[j], vb[i]))
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)

        top_pt = Vector((0.0, 0.0, z_ridge))
        eave_pt = Vector((0.0, y_eave_out, z_eave))
        u_dir = Vector((1.0, 0.0, 0.0))
        v_dir = (eave_pt - top_pt).normalized()
        w_dir = Vector((0.0, side * SIN_PITCH, COS_PITCH)).normalized()
        inv = 1.0 / max(1e-4, float(units_per_tile))

        def uv_fn(face: bmesh.types.BMFace) -> None:
            n = face.normal
            du = abs(n.dot(u_dir))
            dv = abs(n.dot(v_dir))
            dw = abs(n.dot(w_dir))
            for loop in face.loops:
                rel = loop.vert.co - top_pt
                lu = rel.dot(u_dir) * inv
                lv = rel.dot(v_dir) * inv
                lw = rel.dot(w_dir) * inv
                if dw >= dv and dw >= du:
                    loop[self.uv_layer].uv = (lu, -lv)
                elif dv >= du:
                    loop[self.uv_layer].uv = (lu, lw)
                else:
                    loop[self.uv_layer].uv = (lv, lw)

        self._merge_tmp(tmp, uv_fn)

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
# Wall decomposition helper (exact rectangular cutouts + convex collision)
# ---------------------------------------------------------------------------
def decompose_wall_segments(
    u0: float,
    u1: float,
    z0: float,
    z1: float,
    openings: list[tuple[float, float, float, float]],
) -> list[tuple[float, float, float, float]]:
    """Decompose a wall rectangle [u0,u1] x [z0,z1] around rectangular openings into solid boxes."""
    cuts = [u0, u1]
    for oa, ob, _, _ in openings:
        cuts.append(max(u0, min(u1, oa)))
        cuts.append(max(u0, min(u1, ob)))
    cuts.sort()
    uniq_cuts: list[float] = []
    for c in cuts:
        if not uniq_cuts or abs(c - uniq_cuts[-1]) > 0.5:
            uniq_cuts.append(c)

    rects: list[tuple[float, float, float, float]] = []
    for i in range(len(uniq_cuts) - 1):
        a, b = uniq_cuts[i], uniq_cuts[i + 1]
        if b - a < 0.5:
            continue
        mid = 0.5 * (a + b)
        covering = []
        for oa, ob, oz0, oz1 in openings:
            if oa <= mid <= ob:
                za = max(z0, oz0)
                zb = min(z1, oz1)
                if zb > za + 0.5:
                    covering.append((za, zb))
        covering.sort()
        cur_z = z0
        for za, zb in covering:
            if za - cur_z >= 0.5:
                rects.append((a, b, cur_z, za))
            cur_z = max(cur_z, zb)
        if z1 - cur_z >= 0.5:
            rects.append((a, b, cur_z, z1))
    return rects


def wall_box_coords(
    along_x: bool, u0: float, u1: float, t0: float, t1: float, z0: float, z1: float
) -> tuple[float, float, float, float, float, float]:
    if along_x:
        return (u0, u1, t0, t1, z0, z1)
    return (t0, t1, u0, u1, z0, z1)


# ---------------------------------------------------------------------------
# Facade openings specification (exact props.rs compatibility)
# Each opening: (kind, center_u, width, z0, z1)
# ---------------------------------------------------------------------------
FRONT_OPENINGS = [
    ("window", -130.0, 64.0, FLOOR0_Z + 44.0, FLOOR0_Z + 112.0),
    ("door", 0.0, 80.0, FLOOR0_Z, FLOOR0_Z + 112.0),
    ("window", 130.0, 64.0, FLOOR0_Z + 44.0, FLOOR0_Z + 112.0),
    ("window", -130.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
    ("window", 0.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
    ("window", 130.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
]

REAR_OPENINGS = [
    ("door", 130.0, 80.0, FLOOR0_Z, FLOOR0_Z + 112.0),
    ("window", -40.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
    ("window", 130.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
]

LEFT_OPENINGS = [
    ("window", 0.0, 64.0, FLOOR0_Z + 44.0, FLOOR0_Z + 112.0),
    ("window", 0.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
]

RIGHT_OPENINGS = [
    ("window", -40.0, 64.0, FLOOR0_Z + 44.0, FLOOR0_Z + 112.0),
    ("window", -40.0, 64.0, FLOOR1_Z + 44.0, FLOOR1_Z + 112.0),
]


def create_roof_material(*, lod1: bool) -> bpy.types.Material:
    """Original red clay-tile roof (LOD1 drops the normal map to stay small)."""
    return prop_lib.make_original_material(
        "iv_clay_roof",
        SHARED_TEX / "clay_roof_albedo.jpg",
        normal_path=None if lod1 else SHARED_TEX / "clay_roof_n.jpg",
        roughness=0.82,
    )


def create_materials(manifest: dict[str, dict], *, lod1: bool = False) -> dict[str, bpy.types.Material]:
    return {
        "plaster": prop_lib.make_vfs_material(
            "textures/egypt_walls_sd/stucco02",
            fallback_srgb=(0.5579, 0.5082, 0.4503),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "stone": prop_lib.make_vfs_material(
            "textures/castle_wall/castle_c17",
            fallback_srgb=(0.3113, 0.3117, 0.2991),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "roof": create_roof_material(lod1=lod1),
        "timber": prop_lib.make_vfs_material(
            "textures/town_wood/wood_c01",
            fallback_srgb=(0.1924, 0.1764, 0.1767),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "trim": prop_lib.make_vfs_material(
            "textures/wood/wood_m06a",
            fallback_srgb=(0.1479, 0.101, 0.0719),
            roughness=0.84,
            metallic=0.0,
            preview_manifest=manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/wood/wood_m02",
            fallback_srgb=(0.1927, 0.1549, 0.1237),
            roughness=0.86,
            metallic=0.0,
            preview_manifest=manifest,
        ),
    }


def add_wall_opening_trim(
    acc_timber: MaterialMeshAccumulator,
    acc_trim: MaterialMeshAccumulator,
    acc_stone: MaterialMeshAccumulator,
    *,
    along_x: bool,
    out_sign: float,
    t_outer: float,
    t_inner: float,
    kind: str,
    cu: float,
    width: float,
    z0: float,
    z1: float,
) -> None:
    """Add recessed timber reveal jambs, exterior casing, chunky lintel, sill, and window mullions."""
    u_lo = cu - 0.5 * width
    u_hi = cu + 0.5 * width
    ta, tb = min(t_outer, t_inner), max(t_outer, t_inner)

    # Reveal liners tucked flush inside the cutout (cutout is widened by +2.5u on sides/top/bottom
    # so lining with 2.5u wood leaves the full nominal doorway/window clear width with zero overlap!)
    liner = 2.5
    if kind == "door":
        # Left & right recessed jamb liners + head liner (head spans strictly between side jambs!)
        for ju0, ju1 in ((u_lo - liner, u_lo), (u_hi, u_hi + liner)):
            acc_trim.add_box(
                *wall_box_coords(along_x, ju0, ju1, ta, tb, z0, z1 + liner),
                units_per_tile=96.0,
            )
        acc_trim.add_box(
            *wall_box_coords(along_x, u_lo, u_hi, ta, tb, z1, z1 + liner),
            units_per_tile=96.0,
        )
        # Exterior timber side posts / architrave casing proud of outer wall (z0 .. z1 + 1.0, strictly under lintel)
        ext_a = t_outer
        ext_b = t_outer + out_sign * 3.5
        for cu0, cu1 in ((u_lo - 7.5, u_lo), (u_hi, u_hi + 7.5)):
            acc_timber.add_box(
                *wall_box_coords(along_x, cu0, cu1, ext_a, ext_b, z0, z1 + 1.0),
                units_per_tile=96.0,
            )
        # Heavy overhanging timber doorway lintel header (sits cleanly above casings at z1 + 1.0)
        lin_a = t_outer
        lin_b = t_outer + out_sign * 5.0
        acc_timber.add_box(
            *wall_box_coords(along_x, u_lo - 10.0, u_hi + 10.0, lin_a, lin_b, z1 + 1.0, z1 + 12.0),
            bevel_width=0.9,
            units_per_tile=96.0,
            rot90=True,
        )
        # Interior lintel header
        in_a = t_inner
        in_b = t_inner - out_sign * 2.5
        acc_trim.add_box(
            *wall_box_coords(along_x, u_lo - 8.0, u_hi + 8.0, in_a, in_b, z1 + 1.0, z1 + 10.0),
            units_per_tile=96.0,
        )
        # Weathered stone threshold doorstep (sunk to SINK_Z, top at FLOOR0_Z = 4.0, strictly outside t_outer)
        step_a = t_outer
        step_b = t_outer + out_sign * 15.0
        acc_stone.add_box(
            *wall_box_coords(along_x, u_lo - 10.0, u_hi + 10.0, step_a, step_b, SINK_Z, FLOOR0_Z),
            bevel_width=1.0,
            units_per_tile=96.0,
        )
    else:
        # Window recessed reveal jambs + head + sill liner (head & sill span strictly between side jambs!)
        for ju0, ju1 in ((u_lo - liner, u_lo), (u_hi, u_hi + liner)):
            acc_trim.add_box(
                *wall_box_coords(along_x, ju0, ju1, ta, tb, z0 - liner, z1 + liner),
                units_per_tile=96.0,
            )
        acc_trim.add_box(
            *wall_box_coords(along_x, u_lo, u_hi, ta, tb, z1, z1 + liner),
            units_per_tile=96.0,
        )
        acc_trim.add_box(
            *wall_box_coords(along_x, u_lo, u_hi, ta, tb, z0 - liner, z0),
            units_per_tile=96.0,
        )

        # Exterior timber window casing (sides, strictly between sill top z0 and lintel bottom z1)
        ext_a = t_outer
        ext_b = t_outer + out_sign * 3.2
        for cu0, cu1 in ((u_lo - 6.0, u_lo), (u_hi, u_hi + 6.0)):
            acc_timber.add_box(
                *wall_box_coords(along_x, cu0, cu1, ext_a, ext_b, z0, z1),
                units_per_tile=96.0,
            )

        # Protruding timber window lintel header (strictly above z1, width u_lo - 7.5 .. u_hi + 7.5)
        lin_a = t_outer
        lin_b = t_outer + out_sign * 4.5
        acc_timber.add_box(
            *wall_box_coords(along_x, u_lo - 7.5, u_hi + 7.5, lin_a, lin_b, z1, z1 + 8.5),
            units_per_tile=96.0,
            rot90=True,
        )

        # Protruding chamfered window sill (strictly below z0, width u_lo - 7.5 .. u_hi + 7.5)
        sill_a = t_outer
        sill_b = t_outer + out_sign * 5.5
        acc_timber.add_box(
            *wall_box_coords(along_x, u_lo - 7.5, u_hi + 7.5, sill_a, sill_b, z0 - 6.5, z0),
            units_per_tile=96.0,
            rot90=True,
        )

        # Interior sill ledge
        in_a = t_inner
        in_b = t_inner - out_sign * 3.0
        acc_trim.add_box(
            *wall_box_coords(along_x, u_lo - 5.0, u_hi + 5.0, in_a, in_b, z0 - 5.5, z0),
            units_per_tile=96.0,
        )

        # Recessed cross-mullion casement bars (split transom around vertical mullion so zero overlap!)
        m_mid = 0.5 * (t_outer + t_inner) + out_sign * 1.5
        m_a, m_b = m_mid - 1.5, m_mid + 1.5
        # Vertical center mullion
        acc_trim.add_box(
            *wall_box_coords(along_x, cu - 1.6, cu + 1.6, m_a, m_b, z0, z1),
            units_per_tile=96.0,
        )
        # Horizontal transom bars cleanly abutting vertical center mullion
        z_transom = z0 + (z1 - z0) * 0.62
        acc_trim.add_box(
            *wall_box_coords(along_x, u_lo, cu - 1.6, m_a, m_b, z_transom - 1.6, z_transom + 1.6),
            units_per_tile=96.0,
        )
        acc_trim.add_box(
            *wall_box_coords(along_x, cu + 1.6, u_hi, m_a, m_b, z_transom - 1.6, z_transom + 1.6),
            units_per_tile=96.0,
        )


def build_fachwerk_upper_wall(
    acc_timber: MaterialMeshAccumulator,
    *,
    along_x: bool,
    out_sign: float,
    t_outer: float,
    u_min: float,
    u_max: float,
    upper_windows: list[tuple[float, float, float, float]],
) -> None:
    """Build proud half-timbered (Fachwerk) framing on one upper-storey facade (Z = 161..303.4).

    All members either cleanly abut with zero overlap or stagger both inner and outer depth
    planes by >= 0.6u so zero coplanar faces exist in LOD0 or LOD1.
    """
    n_hint = (0.0, out_sign, 0.0) if along_x else (out_sign, 0.0, 0.0)

    z_bot = FLOOR1_Z + 1.0          # 161.0 (sits right on belt course)
    z_top = WALL_TOP_Z - 11.0       # 293.0 (underside of eaves plate beam)
    z_eave_top = WALL_TOP_Z - 0.6   # 303.4 (0.6u below wall top 304.0 to avoid coplanar overlap)
    z_sill = FLOOR1_Z + 38.0        # 198.0 (horizontal breastsummer / sill rail)
    z_head = FLOOR1_Z + 114.0       # 274.0 (horizontal head rail)

    # Top eaves plate beam (Z = 293..303.4); front/rear wrap corners, left/right abut cleanly at ±HALF_Y
    eave_p = 4.6
    eave_u0 = (u_min - eave_p) if along_x else u_min
    eave_u1 = (u_max + eave_p) if along_x else u_max
    acc_timber.add_box(
        *wall_box_coords(along_x, eave_u0, eave_u1, t_outer, t_outer + out_sign * eave_p, z_top, z_eave_top),
        units_per_tile=96.0,
        rot90=True,
    )

    # Build ordered list of non-overlapping vertical post intervals (p0, p1)
    # Corner posts wrap on along_x faces and abut cleanly at u_min/u_max on side faces
    post_p = 4.2
    corner_w = 12.0
    post_w = 10.0
    win_spans: list[tuple[float, float]] = []
    post_intervals: list[tuple[float, float]] = [
        (u_min - post_p if along_x else u_min, u_min + corner_w),
        (u_max - corner_w, u_max + post_p if along_x else u_max),
    ]
    for cu, w, _, _ in upper_windows:
        # Leave exact ±7.5u clearance for window sill & lintel
        wl, wr = cu - 0.5 * w - 7.5, cu + 0.5 * w + 7.5
        win_spans.append((wl, wr))
        post_intervals.append((wl - post_w, wl))
        post_intervals.append((wr, wr + post_w))

    # Sort & merge any overlapping/touching post intervals
    post_intervals.sort()
    merged_posts: list[tuple[float, float]] = []
    for pa, pb in post_intervals:
        if not merged_posts or pa > merged_posts[-1][1] + 2.0:
            merged_posts.append((pa, pb))
        else:
            merged_posts[-1] = (merged_posts[-1][0], max(merged_posts[-1][1], pb))

    # Add intermediate post in any very wide solid bay (> 120u)
    extra_posts: list[tuple[float, float]] = []
    for i in range(len(merged_posts) - 1):
        a = merged_posts[i][1]
        b = merged_posts[i + 1][0]
        mid = 0.5 * (a + b)
        in_win = any(wl - 1.0 <= mid <= wr + 1.0 for wl, wr in win_spans)
        if not in_win and (b - a) > 120.0:
            extra_posts.append((mid - 0.5 * post_w, mid + 0.5 * post_w))
    all_posts = sorted(merged_posts + extra_posts)

    # Vertical posts (proud +4.2u)
    for pa, pb in all_posts:
        acc_timber.add_box(
            *wall_box_coords(along_x, pa, pb, t_outer, t_outer + out_sign * post_p, z_bot, z_top),
            units_per_tile=96.0,
        )

    # Horizontal sill & head rails split cleanly between posts (proud +3.4u, skipping window bays)
    rail_p = 3.4
    for i in range(len(all_posts) - 1):
        a = all_posts[i][1]
        b = all_posts[i + 1][0]
        if b - a < 4.0:
            continue
        mid = 0.5 * (a + b)
        in_win = any(wl - 1.0 <= mid <= wr + 1.0 for wl, wr in win_spans)
        if not in_win:
            acc_timber.add_box(
                *wall_box_coords(along_x, a, b, t_outer, t_outer + out_sign * rail_p, z_sill - 4.0, z_sill + 4.0),
                units_per_tile=96.0,
                rot90=True,
            )
            acc_timber.add_box(
                *wall_box_coords(along_x, a, b, t_outer, t_outer + out_sign * rail_p, z_head - 3.5, z_head + 4.5),
                units_per_tile=96.0,
                rot90=True,
            )

    # Iconic diagonal corner braces (Streben) in the leftmost and rightmost solid bays!
    # Staggered BOTH inner (t_outer - 0.6) and outer (t_outer + 2.6) relative to rails (t_outer..t_outer+3.4)
    brace_depth = 3.2
    brace_t_mid = t_outer + out_sign * 1.0  # spans t_outer - 0.6 .. t_outer + 2.6

    def pt(u: float, z: float) -> tuple[float, float, float]:
        return (u, brace_t_mid, z) if along_x else (brace_t_mid, u, z)

    if len(all_posts) >= 2:
        # Left corner bay
        u_l0 = all_posts[0][1] + 1.5
        u_l1 = all_posts[1][0] - 1.5
        mid_l = 0.5 * (u_l0 + u_l1)
        if (u_l1 - u_l0 > 20.0) and not any(wl <= mid_l <= wr for wl, wr in win_spans):
            acc_timber.add_beam(
                pt(u_l1, z_bot + 2.5),
                pt(u_l0, z_top - 2.5),
                width=8.0,
                depth=brace_depth,
                normal_hint=n_hint,
                bevel_width=0.0,
            )
        # Right corner bay
        u_r0 = all_posts[-2][1] + 1.5
        u_r1 = all_posts[-1][0] - 1.5
        mid_r = 0.5 * (u_r0 + u_r1)
        if (u_r1 - u_r0 > 20.0) and not any(wl <= mid_r <= wr for wl, wr in win_spans):
            acc_timber.add_beam(
                pt(u_r0, z_bot + 2.5),
                pt(u_r1, z_top - 2.5),
                width=8.0,
                depth=brace_depth,
                normal_hint=n_hint,
                bevel_width=0.0,
            )


def build_gable_fachwerk(
    acc_timber: MaterialMeshAccumulator,
    *,
    x_outer: float,
    out_sign: float,
) -> None:
    """Build half-timbered framing on a triangular gable end (X = +-224, Z = 304..440).

    All members either cleanly abut or stagger both X planes by >= 0.6u so zero coplanar faces exist.
    """
    n_hint = (out_sign, 0.0, 0.0)
    x_a = x_outer
    x_b = x_outer + out_sign * 3.8

    z_base = WALL_TOP_Z
    z_tie_top = z_base + 8.5      # 312.5
    z_collar = WALL_TOP_Z + 66.0  # 370.0
    z_col_bot = z_collar - 4.5    # 365.5
    z_col_top = z_collar + 4.5    # 374.5
    y_collar = (RIDGE_Z - 8.0 - z_collar) / TAN_PITCH

    # Horizontal gable tie beam at Z = 304..312.5 (cleanly above eaves plate top 303.4!)
    y_tie = HALF_Y - 14.0
    acc_timber.add_box(
        x_a, x_b, -y_tie, y_tie, z_base, z_tie_top,
        units_per_tile=96.0, rot90=True,
    )
    # Horizontal collar beam at Z = 365.5..374.5
    acc_timber.add_box(
        x_a, x_b, -y_collar + 4.0, y_collar - 4.0, z_col_bot, z_col_top,
        units_per_tile=96.0, rot90=True,
    )
    # Central king post split cleanly below & above collar beam
    acc_timber.add_box(
        x_a, x_b, -5.0, 5.0, z_tie_top, z_col_bot,
        units_per_tile=96.0,
    )
    acc_timber.add_box(
        x_a, x_b, -5.0, 5.0, z_col_top, RIDGE_Z - 12.0,
        units_per_tile=96.0,
    )
    # Two vertical queen posts cleanly between tie beam and collar/slope
    for sy in (-1.0, 1.0):
        qy = sy * 68.0
        qz_top = min(z_col_bot, WALL_TOP_Z + (HALF_Y - abs(qy)) * TAN_PITCH - 8.0)
        acc_timber.add_box(
            x_a, x_b, qy - 4.5, qy + 4.5, z_tie_top, qz_top,
            units_per_tile=96.0,
        )
        # Diagonal gable brace staggered in depth (x_outer - 0.6 .. x_outer + 3.0)
        acc_timber.add_beam(
            (x_outer + out_sign * 1.2, sy * 124.0, z_tie_top + 1.0),
            (x_outer + out_sign * 1.2, sy * (y_collar - 8.0), z_col_bot - 1.0),
            width=7.0,
            depth=3.6,
            normal_hint=n_hint,
            bevel_width=0.0,
        )
        # Sloped verge timber staggered proud (+0.6u) and stopping clear of apex ridge center (y = ±5.0)
        acc_timber.add_beam(
            (x_outer + out_sign * 2.0, sy * (HALF_Y - 5.0), z_base + 4.5),
            (x_outer + out_sign * 2.0, sy * 5.0, RIDGE_Z - 11.5),
            width=7.5,
            depth=5.0,
            normal_hint=n_hint,
            bevel_width=0.0,
        )


def build_roof_and_chimney(
    acc_roof: MaterialMeshAccumulator,
    acc_plaster: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
    acc_trim: MaterialMeshAccumulator,
    acc_stone: MaterialMeshAccumulator,
    *,
    lod1: bool,
) -> None:
    """Build 38-deg pitched slate gable roof with eaves, bargeboards, rafter tails, and stone chimney."""
    a = HALF_X
    b = HALF_Y
    o = OVERHANG
    roof_th = 11.0

    # Two pitched roof slopes mitered cleanly at Y = 0 and pulled 0.6u inside ridge cap ends
    for side in (-1.0, 1.0):
        acc_roof.add_mitered_roof_slope_x(
            -a - o + 0.6,
            a + o - 0.6,
            side,
            b + o,
            EAVE_Z,
            RIDGE_Z,
            roof_th,
            units_per_tile=128.0,
        )

    # Ridge cap tiles along apex (spans exact -248..+248, overhanging roof slope ends by 0.6u)
    acc_roof.add_box(
        -a - o, a + o, -8.5, 8.5, RIDGE_Z - 5.0, RIDGE_Z + 5.5,
        bevel_width=1.8 if not lod1 else 0.0,
        units_per_tile=96.0,
    )

    # Gable triangles (plaster, starting cleanly at Z = WALL_TOP_Z with zero overlap with lower walls)
    for gx0, gx1 in ((-a, -a + WALL_T), (a - WALL_T, a)):
        acc_plaster.add_gable_prism_x(gx0, gx1, b, WALL_TOP_Z, RIDGE_Z - 6.0, units_per_tile=128.0)

    if not lod1:
        # Timber bargeboards tucked cleanly under the slate roof verge (staying strictly inside Y = +-200, X inside +-247.4)
        for gx in (-a - o + 4.2, a + o - 4.2):
            for side in (-1.0, 1.0):
                normal = Vector((0.0, side * SIN_PITCH, COS_PITCH)).normalized()
                # Shift bargeboard centerline 8u below outer slate surface; stop well clear of Y = 0 under ridge cap
                y_top_raw = 13.5
                p_eave = Vector((gx, side * (b + o - 5.5), WALL_TOP_Z - (o - 5.5) * TAN_PITCH)) - normal * 8.0
                p_top = Vector((gx, side * y_top_raw, RIDGE_Z - y_top_raw * TAN_PITCH)) - normal * 8.0
                acc_timber.add_beam(
                    p_eave,
                    p_top,
                    width=11.0,
                    depth=6.0,
                    normal_hint=(1.0 if gx > 0 else -1.0, 0.0, 0.0),
                    bevel_width=0.0,
                )

        # Horizontal timber eaves fascia boards tucked cleanly beneath Y = +-200
        for side in (-1.0, 1.0):
            fy0 = side * (b + o - 5.0)
            fy1 = side * (b + o - 0.5)
            acc_timber.add_box(
                -a - o + 1.0, a + o - 1.0, fy0, fy1, EAVE_Z - 14.0, EAVE_Z - 5.0,
                units_per_tile=96.0, rot90=True,
            )
            # Exposed rafter tails projecting beneath the overhanging eaves every 48u
            for rx in range(-216, 217, 48):
                p_in = Vector((float(rx), side * (b - 2.0), WALL_TOP_Z - 9.0))
                p_out = Vector((float(rx), side * (b + o - 5.0), EAVE_Z - 11.0))
                acc_trim.add_beam(
                    p_in,
                    p_out,
                    width=6.0,
                    depth=8.0,
                    normal_hint=(0.0, side * SIN_PITCH, COS_PITCH),
                    bevel_width=0.0,
                )

        # Interior ceiling slab under attic + exposed timber ceiling joists
        acc_trim.add_box(IX0, IX1, IY0, IY1, CEIL_Z, WALL_TOP_Z, units_per_tile=128.0)
        for jx in range(-176, 177, 64):
            acc_timber.add_box(
                jx - 5.0, jx + 5.0, IY0, IY1, CEIL_Z - 7.0, CEIL_Z,
                units_per_tile=96.0, rot90=True,
            )

    # Weathered stone chimney at (150, 60) rising cleanly to exact Z = 455.0
    cx, cy, ch = CHIMNEY_X, CHIMNEY_Y, CHIMNEY_HALF
    acc_stone.add_box(
        cx - ch, cx + ch, cy - ch, cy + ch, 340.0, CHIMNEY_TOP_Z - 10.0,
        bevel_width=1.0 if not lod1 else 0.0,
        units_per_tile=96.0,
    )
    if lod1:
        acc_stone.add_box(
            cx - ch - 3.0, cx + ch + 3.0, cy - ch - 3.0, cy + ch + 3.0,
            CHIMNEY_TOP_Z - 10.0, CHIMNEY_TOP_Z,
            units_per_tile=96.0,
        )
    else:
        # Stepped corbelled chimney crown cap
        acc_stone.add_box(
            cx - ch - 4.0, cx + ch + 4.0, cy - ch - 4.0, cy + ch + 4.0,
            CHIMNEY_TOP_Z - 10.0, CHIMNEY_TOP_Z - 3.5,
            bevel_width=1.0,
            units_per_tile=96.0,
        )
        # Hollow chimney rim walls up to exact Z = 455.0 with recessed flue opening
        rim = 5.5
        acc_stone.add_box(cx - ch, cx + ch, cy - ch, cy - ch + rim, CHIMNEY_TOP_Z - 3.5, CHIMNEY_TOP_Z, units_per_tile=96.0)
        acc_stone.add_box(cx - ch, cx + ch, cy + ch - rim, cy + ch, CHIMNEY_TOP_Z - 3.5, CHIMNEY_TOP_Z, units_per_tile=96.0)
        acc_stone.add_box(cx - ch, cx - ch + rim, cy - ch + rim, cy + ch - rim, CHIMNEY_TOP_Z - 3.5, CHIMNEY_TOP_Z, units_per_tile=96.0)
        acc_stone.add_box(cx + ch - rim, cx + ch, cy - ch + rim, cy + ch - rim, CHIMNEY_TOP_Z - 3.5, CHIMNEY_TOP_Z, units_per_tile=96.0)
        # Dark recessed flue floor sitting cleanly inside the hollow rim walls above the crown cap
        acc_trim.add_box(
            cx - ch + rim, cx + ch - rim, cy - ch + rim, cy + ch - rim,
            CHIMNEY_TOP_Z - 3.5, CHIMNEY_TOP_Z - 2.0,
            units_per_tile=64.0,
        )


def build_interior_floors_and_stairs(
    acc_floor: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
    acc_trim: MaterialMeshAccumulator,
) -> None:
    """Build ground floor, upper floor slabs with stairwell hole, timber joists, stairs, and balustrade."""
    # Ground floor plank slab (Z = -24..0)
    acc_floor.add_box(IX0, IX1, IY0, IY1, SINK_Z, FLOOR0_Z, units_per_tile=128.0)

    # Upper floor plank slabs around stairwell hole (Z = 144..160)
    z0, z1 = FLOOR1_Z - SLAB_T, FLOOR1_Z
    acc_floor.add_box(IX0, IX1, IY0, HOLE_Y0, z0, z1, units_per_tile=128.0)
    acc_floor.add_box(IX0, HOLE_X0, HOLE_Y0, IY1, z0, z1, units_per_tile=128.0)
    acc_floor.add_box(HOLE_X1, IX1, HOLE_Y0, IY1, z0, z1, units_per_tile=128.0)

    # Stairwell trim fascia framing the open floor cutout (embed 0.6u into rear wall so zero overlap at IY1)
    acc_timber.add_box(HOLE_X0 - 2.0, HOLE_X1 + 2.0, HOLE_Y0 - 2.0, HOLE_Y0 + 2.0, z0 - 1.0, z1 + 0.5, units_per_tile=96.0, rot90=True)
    acc_timber.add_box(HOLE_X0 - 2.0, HOLE_X0 + 2.0, HOLE_Y0 + 2.0, IY1 + 0.6, z0 - 1.0, z1 + 0.5, units_per_tile=96.0, rot90=True)
    acc_timber.add_box(HOLE_X1 - 2.0, HOLE_X1 + 2.0, HOLE_Y0 + 2.0, IY1 + 0.6, z0 - 1.0, z1 + 0.5, units_per_tile=96.0, rot90=True)

    # Exposed timber ceiling joists beneath upper floor slab (ground floor ceiling detail)
    for jx in range(-176, 177, 64):
        joist_y1 = HOLE_Y0 if (HOLE_X0 - 6.0 <= jx <= HOLE_X1 + 6.0) else IY1
        acc_timber.add_box(
            jx - 5.0, jx + 5.0, IY0, joist_y1, z0 - 8.0, z0,
            units_per_tile=96.0, rot90=True,
        )

    # Wooden staircase: 10 steps (15.6u rise x 20u run) from x=-136 to x=+64 along y=+88..+160
    for i in range(STAIR_STEPS):
        sx = STAIR_SX0 + i * STAIR_RUN
        step_top = FLOOR0_Z + (i + 1) * STAIR_RISE
        # Solid timber riser block underneath
        acc_trim.add_box(
            sx + 1.0, sx + STAIR_RUN, STAIR_SY0 + 3.0, STAIR_SY1,
            FLOOR0_Z, step_top - 3.0,
            units_per_tile=96.0,
        )
        # Plank tread with 1.5u overhanging bullnose
        acc_floor.add_box(
            sx - 1.5, sx + STAIR_RUN, STAIR_SY0 + 1.0, STAIR_SY1,
            step_top - 3.0, step_top,
            units_per_tile=96.0,
        )

    # Sloped stair stringer beam along open side (y = 86.5..90.5, strictly clear of risers at y >= 91 and newel post)
    acc_timber.add_beam(
        (STAIR_SX0, STAIR_SY0 + 0.5, FLOOR0_Z + 4.0),
        (STAIR_SX1, STAIR_SY0 + 0.5, FLOOR1_Z - 4.0),
        width=16.0,
        depth=4.0,
        normal_hint=(0.0, -1.0, 0.0),
        bevel_width=0.0,
    )

    # Stair handrail + newel posts along open side of flight (lower newel sits cleanly ahead of first riser,
    # and the sloped handrail runs straight at y = STAIR_SY0 so it stays clear of ground_mid at y <= 86.0)
    acc_timber.add_box(STAIR_SX0 - 5.5, STAIR_SX0 + 0.5, STAIR_SY0 - 2.5, STAIR_SY0 + 3.5, FLOOR0_Z, FLOOR0_Z + 42.0, units_per_tile=96.0)
    acc_timber.add_box(STAIR_SX1 - 3.0, STAIR_SX1 + 3.0, HOLE_Y0 - 3.0, STAIR_SY0 + 2.0, FLOOR1_Z, FLOOR1_Z + 38.0, units_per_tile=96.0)
    acc_timber.add_beam(
        (STAIR_SX0 - 2.0, STAIR_SY0, FLOOR0_Z + 38.0),
        (STAIR_SX1, STAIR_SY0, FLOOR1_Z + 34.0),
        width=4.5,
        depth=3.2,
        normal_hint=(0.0, -1.0, 0.0),
        bevel_width=0.0,
    )

    # Upper floor stairwell balustrade along y = HOLE_Y0 (from HOLE_X0 to HOLE_X1) and x = HOLE_X0
    rail_z = FLOOR1_Z + 34.0
    # Corner newel post at (HOLE_X0, HOLE_Y0) + wall post at (HOLE_X0, IY1)
    acc_timber.add_box(HOLE_X0 - 3.0, HOLE_X0 + 3.0, HOLE_Y0 - 3.0, HOLE_Y0 + 3.0, FLOOR1_Z, FLOOR1_Z + 38.0, units_per_tile=96.0)
    acc_timber.add_box(HOLE_X0 - 3.0, HOLE_X0 + 3.0, IY1 - 6.0, IY1, FLOOR1_Z, FLOOR1_Z + 38.0, units_per_tile=96.0)
    # Top rails cleanly abutting newel posts without overlapping at corners
    acc_timber.add_box(HOLE_X0 + 3.0, HOLE_X1 - 3.0, HOLE_Y0 - 2.2, HOLE_Y0 + 2.2, rail_z - 2.0, rail_z + 2.0, units_per_tile=96.0, rot90=True)
    acc_timber.add_box(HOLE_X0 - 2.2, HOLE_X0 + 2.2, HOLE_Y0 + 3.0, IY1 - 6.0, rail_z - 2.0, rail_z + 2.0, units_per_tile=96.0, rot90=True)
    # Vertical balusters along stairwell edge
    bx = HOLE_X0 + 20.0
    while bx < HOLE_X1 - 12.0:
        acc_trim.add_box(bx - 1.5, bx + 1.5, HOLE_Y0 - 1.5, HOLE_Y0 + 1.5, FLOOR1_Z, rail_z - 2.0, units_per_tile=96.0)
        bx += 20.0
    by = HOLE_Y0 + 20.0
    while by < IY1 - 12.0:
        acc_trim.add_box(HOLE_X0 - 1.5, HOLE_X0 + 1.5, by - 1.5, by + 1.5, FLOOR1_Z, rail_z - 2.0, units_per_tile=96.0)
        by += 20.0


# ---------------------------------------------------------------------------
# Interior partitions (fightable room layout)
# Each partition: (name, along_x, t0, t1, u0, u1, z0, z1, doors[(center_u, clear_w, clear_h)])
# ---------------------------------------------------------------------------
PART_T = 8.0
INTERIOR_DOOR_W = 88.0
INTERIOR_DOOR_H = 112.0
PARTITIONS = [
    # Ground floor: west parlour (stair foot) | east kitchen, wall along Y at x = -76..-68
    ("ground_mid", False, -76.0, -68.0, IY0, STAIR_SY0 - 2.0, FLOOR0_Z, FLOOR1_Z - SLAB_T,
     [(-24.0, INTERIOR_DOOR_W, INTERIOR_DOOR_H)]),
    # Upper floor: front-west room A | front-east room C, wall along Y at x = 76..84
    ("upper_ac", False, 76.0, 84.0, IY0, 0.0, FLOOR1_Z, CEIL_Z,
     [(-80.0, INTERIOR_DOOR_W, INTERIOR_DOOR_H)]),
    # Upper floor: front-east room C | rear-east landing B, wall along X at y = 0..8
    ("upper_cb", True, 0.0, 8.0, 76.0, IX1, FLOOR1_Z, CEIL_Z,
     [(136.0, INTERIOR_DOOR_W, INTERIOR_DOOR_H)]),
]

# Ground-floor kitchen hearth (waist-high stone cover against the +X wall)
HEARTH = (IX1 - 32.0, IX1, 24.0, 96.0, FLOOR0_Z, FLOOR0_Z + 56.0)


def build_interior_partitions(
    acc_plaster: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
    acc_stone: MaterialMeshAccumulator,
    *,
    collision: bool,
) -> None:
    """Plaster partition walls with timber-cased doorways (clear >= 88 x 112) + convex col boxes."""
    for name, along_x, t0, t1, u0, u1, z0, z1, doors in PARTITIONS:
        holes = [(cu - 0.5 * w, cu + 0.5 * w, z0, z0 + h) for cu, w, h in doors]
        for ra, rb, rza, rzb in decompose_wall_segments(u0, u1, z0, z1, holes):
            acc_plaster.add_box(*wall_box_coords(along_x, ra, rb, t0, t1, rza, rzb), units_per_tile=128.0)
        if collision:
            for idx, (ca, cb, cza, czb) in enumerate(decompose_wall_segments(u0, u1, z0, z1, holes)):
                x0, x1, y0, y1, zz0, zz1 = wall_box_coords(along_x, ca, cb, t0, t1, cza, czb)
                prop_lib.add_col_box(
                    f"part_{name}_{idx:02d}",
                    (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (zz0 + zz1)),
                    (abs(x1 - x0), abs(y1 - y0), abs(zz1 - zz0)),
                    surface="",
                )
        # Timber door casings (outside the clear opening) + lintels on both faces
        for cu, w, h in doors:
            a, b = cu - 0.5 * w, cu + 0.5 * w
            for fa, fb in ((t0 - 2.0, t0), (t1, t1 + 2.0)):
                for pa, pb in ((a - 7.0, a), (b, b + 7.0)):
                    acc_timber.add_box(*wall_box_coords(along_x, pa, pb, fa, fb, z0, z0 + h), units_per_tile=96.0)
                acc_timber.add_box(
                    *wall_box_coords(along_x, a - 7.0, b + 7.0, fa, fb, z0 + h, z0 + h + 9.0),
                    units_per_tile=96.0,
                    rot90=True,
                )
            # Thin plank threshold
            acc_timber.add_box(*wall_box_coords(along_x, a, b, t0, t1, z0, z0 + 0.8), units_per_tile=96.0)

    # Stone kitchen hearth with a timber mantel shelf (cover mass)
    hx0, hx1, hy0, hy1, hz0, hz1 = HEARTH
    acc_stone.add_box(hx0, hx1, hy0, hy1, hz0, hz1, bevel_width=1.0, units_per_tile=96.0)
    acc_timber.add_box(hx0 - 4.0, hx1, hy0 - 4.0, hy1 + 4.0, hz1, hz1 + 5.0, units_per_tile=96.0, rot90=True)
    if collision:
        prop_lib.add_col_box(
            "hearth",
            (0.5 * (hx0 + hx1) - 2.0, 0.5 * (hy0 + hy1), 0.5 * (hz0 + hz1 + 5.0)),
            (hx1 - hx0 + 4.0, hy1 - hy0 + 8.0, hz1 + 5.0 - hz0),
            surface="",
        )


def build_house_lod0(manifest: dict[str, dict]) -> None:
    """Build complete detailed LOD0 enterable half-timbered house + convex col_* collision hulls."""
    mats = create_materials(manifest)
    acc_plaster = MaterialMeshAccumulator("house_plaster_walls", mats["plaster"])
    acc_stone = MaterialMeshAccumulator("house_stone_plinth", mats["stone"])
    acc_roof = MaterialMeshAccumulator("house_roof_tiles", mats["roof"])
    acc_timber = MaterialMeshAccumulator("house_timber_framing", mats["timber"])
    acc_trim = MaterialMeshAccumulator("house_wood_trim", mats["trim"])
    acc_floor = MaterialMeshAccumulator("house_floor_planks", mats["floor"])

    # 1. Perimeter walls with exact openings + recessed timber frames + convex col_wall_* boxes
    wall_defs = [
        ("front", True, -1.0, -HALF_Y, -HALF_Y + WALL_T, -HALF_X, HALF_X, FRONT_OPENINGS),
        ("rear", True, 1.0, HALF_Y, HALF_Y - WALL_T, -HALF_X, HALF_X, REAR_OPENINGS),
        ("left", False, -1.0, -HALF_X, -HALF_X + WALL_T, -HALF_Y + WALL_T, HALF_Y - WALL_T, LEFT_OPENINGS),
        ("right", False, 1.0, HALF_X, HALF_X - WALL_T, -HALF_Y + WALL_T, HALF_Y - WALL_T, RIGHT_OPENINGS),
    ]

    for side_name, along_x, out_sign, t_outer, t_inner, u0, u1, openings in wall_defs:
        ta, tb = min(t_outer, t_inner), max(t_outer, t_inner)

        # Render cutouts widened slightly (+2.5u) so recessed wood reveal liners preserve full clear width
        render_holes: list[tuple[float, float, float, float]] = []
        col_holes: list[tuple[float, float, float, float]] = []
        for kind, cu, w, oz0, oz1 in openings:
            half_w = 0.5 * w
            if kind == "door":
                render_holes.append((cu - half_w - 2.5, cu + half_w + 2.5, oz0, oz1 + 2.5))
                col_holes.append((cu - half_w, cu + half_w, oz0, oz1))
            else:
                render_holes.append((cu - half_w - 2.5, cu + half_w + 2.5, oz0 - 2.5, oz1 + 2.5))
                col_holes.append((cu - half_w, cu + half_w, oz0, oz1))

        # Render wall slabs (plaster)
        for ra, rb, rza, rzb in decompose_wall_segments(u0, u1, SINK_Z, WALL_TOP_Z, render_holes):
            acc_plaster.add_box(
                *wall_box_coords(along_x, ra, rb, ta, tb, rza, rzb),
                units_per_tile=128.0,
            )

        # Convex collision boxes for this wall
        for idx, (ca, cb, cza, czb) in enumerate(decompose_wall_segments(u0, u1, SINK_Z, WALL_TOP_Z, col_holes)):
            x0, x1, y0, y1, z0, z1 = wall_box_coords(along_x, ca, cb, ta, tb, cza, czb)
            prop_lib.add_col_box(
                f"wall_{side_name}_{idx:02d}",
                (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)),
                (abs(x1 - x0), abs(y1 - y0), abs(z1 - z0)),
                surface="",
            )

        # Recessed doorway/window timber frames, lintels, sills, mullions, and doorsteps
        for kind, cu, w, oz0, oz1 in openings:
            add_wall_opening_trim(
                acc_timber,
                acc_trim,
                acc_stone,
                along_x=along_x,
                out_sign=out_sign,
                t_outer=t_outer,
                t_inner=t_inner,
                kind=kind,
                cu=cu,
                width=w,
                z0=oz0,
                z1=oz1,
            )

        # Proud exterior stone plinth band (Z = -24..24.5) + cap molding (Z = 24.5..29.0)
        # Cleanly interrupted at doorways (exact +-10u doorstep clearance) and abutted at corners
        door_holes = [(cu - 0.5 * w - 10.0, cu + 0.5 * w + 10.0, SINK_Z, 36.0) for k, cu, w, _, _ in openings if k == "door"]
        plinth_p = 4.5
        cap_p = 5.7
        plinth_u0 = (-HALF_X - plinth_p) if along_x else (-HALF_Y)
        plinth_u1 = (HALF_X + plinth_p) if along_x else (HALF_Y)
        cap_u0 = (-HALF_X - cap_p) if along_x else (-HALF_Y)
        cap_u1 = (HALF_X + cap_p) if along_x else (HALF_Y)
        for pa, pb, pza, pzb in decompose_wall_segments(plinth_u0, plinth_u1, SINK_Z, 24.5, door_holes):
            acc_stone.add_box(
                *wall_box_coords(along_x, pa, pb, t_outer, t_outer + out_sign * plinth_p, pza, pzb),
                units_per_tile=96.0,
            )
        for ca, cb, cza, czb in decompose_wall_segments(cap_u0, cap_u1, 24.5, 29.0, door_holes):
            acc_stone.add_box(
                *wall_box_coords(along_x, ca, cb, t_outer, t_outer + out_sign * cap_p, cza, czb),
                units_per_tile=96.0,
            )

        # Half-timbered (Fachwerk) framing on the upper storey (Z = 160..304)
        upper_wins = [(cu, w, oz0, oz1) for _, cu, w, oz0, oz1 in openings if oz0 >= FLOOR1_Z]
        fu0, fu1 = (-HALF_X, HALF_X) if along_x else (-HALF_Y, HALF_Y)
        build_fachwerk_upper_wall(
            acc_timber,
            along_x=along_x,
            out_sign=out_sign,
            t_outer=t_outer,
            u_min=fu0,
            u_max=fu1,
            upper_windows=upper_wins,
        )

    # 2. Alternating staggered stone corner quoins on the ground storey (Z = 29..135.5, cleanly below corbels!)
    quoin_h = 15.2
    quoin_p = 3.5
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            cx = sx * HALF_X
            cy = sy * HALF_Y
            for qi in range(7):
                qz0 = 29.0 + qi * quoin_h
                qz1 = min(135.5, qz0 + quoin_h - 0.8)
                long_x = (qi % 2 == 0)
                lx = 26.0 if long_x else 15.0
                ly = 15.0 if long_x else 26.0
                # X-running wing along front/rear face (wraps past corner by quoin_p)
                qx0 = (cx - quoin_p) if sx < 0 else (cx - lx)
                qx1 = (cx + lx) if sx < 0 else (cx + quoin_p)
                acc_stone.add_box(qx0, qx1, cy, cy + sy * quoin_p, qz0, qz1, units_per_tile=80.0)
                # Y-running wing along side face (cleanly abuts X-wing at y = cy)
                qy0 = cy if sy < 0 else (cy - ly)
                qy1 = (cy + ly) if sy < 0 else cy
                acc_stone.add_box(cx, cx + sx * quoin_p, qy0, qy1, qz0, qz1, units_per_tile=80.0)

    # 3. Chunky projecting timber belt course at floor-to-floor seam (Z = 146..161) + corbel brackets
    belt_z0, belt_z1 = 146.0, 161.0
    belt_p = 7.0
    acc_timber.add_box(-HALF_X - belt_p, HALF_X + belt_p, -HALF_Y - belt_p, -HALF_Y, belt_z0, belt_z1, bevel_width=1.4, units_per_tile=96.0, rot90=True)
    acc_timber.add_box(-HALF_X - belt_p, HALF_X + belt_p, HALF_Y, HALF_Y + belt_p, belt_z0, belt_z1, bevel_width=1.4, units_per_tile=96.0, rot90=True)
    acc_timber.add_box(-HALF_X - belt_p, -HALF_X, -HALF_Y, HALF_Y, belt_z0, belt_z1, bevel_width=1.4, units_per_tile=96.0, rot90=True)
    acc_timber.add_box(HALF_X, HALF_X + belt_p, -HALF_Y, HALF_Y, belt_z0, belt_z1, bevel_width=1.4, units_per_tile=96.0, rot90=True)

    # Carved-profile corbel brackets supporting the timber belt course cleanly below belt_z0 = 146.0
    for side in (-1.0, 1.0):
        for bx in (-208.0, -130.0, -64.0, 0.0, 64.0, 130.0, 208.0):
            acc_timber.add_box(
                bx - 5.0, bx + 5.0,
                side * HALF_Y, side * (HALF_Y + 6.5),
                136.0, belt_z0,
                units_per_tile=96.0,
            )
        for by in (-158.0, -76.0, 0.0, 76.0, 158.0):
            acc_timber.add_box(
                side * HALF_X, side * (HALF_X + 6.5),
                by - 5.0, by + 5.0,
                136.0, belt_z0,
                units_per_tile=96.0,
            )

    # 4. Gable end Fachwerk framing on -X and +X gables
    build_gable_fachwerk(acc_timber, x_outer=-HALF_X, out_sign=-1.0)
    build_gable_fachwerk(acc_timber, x_outer=HALF_X, out_sign=1.0)

    # 5. Roof slopes, ridge cap, eaves, bargeboards, rafter tails, attic ceiling, and stone chimney
    build_roof_and_chimney(acc_roof, acc_plaster, acc_timber, acc_trim, acc_stone, lod1=False)

    # 6. Interior floors, joists, wooden staircase, and stairwell balustrade
    build_interior_floors_and_stairs(acc_floor, acc_timber, acc_trim)
    build_interior_partitions(acc_plaster, acc_timber, acc_stone, collision=True)

    # 7. Remaining convex collision hulls (floors, stairs ramp, roof attic prism, chimney)
    # Ground floor slab
    prop_lib.add_col_box(
        "floor_ground",
        (0.0, 0.0, 0.5 * (SINK_Z + FLOOR0_Z)),
        (IX1 - IX0, IY1 - IY0, FLOOR0_Z - SINK_Z),
        surface="wood",
    )
    # Upper floor slabs around stairwell hole
    uz = FLOOR1_Z - 0.5 * SLAB_T
    prop_lib.add_col_box(
        "floor_upper_main",
        (0.0, 0.5 * (IY0 + HOLE_Y0), uz),
        (IX1 - IX0, HOLE_Y0 - IY0, SLAB_T),
        surface="wood",
    )
    prop_lib.add_col_box(
        "floor_upper_west",
        (0.5 * (IX0 + HOLE_X0), 0.5 * (HOLE_Y0 + IY1), uz),
        (HOLE_X0 - IX0, IY1 - HOLE_Y0, SLAB_T),
        surface="wood",
    )
    prop_lib.add_col_box(
        "floor_upper_east",
        (0.5 * (HOLE_X1 + IX1), 0.5 * (HOLE_Y0 + IY1), uz),
        (IX1 - HOLE_X1, IY1 - HOLE_Y0, SLAB_T),
        surface="wood",
    )
    # Smooth walkable convex ramp hull for interior stairs (10 unique vertices)
    stair_profile = [
        (STAIR_SX0, FLOOR0_Z),
        (STAIR_SX0, FLOOR0_Z + STAIR_RISE),
        (STAIR_SX1 - STAIR_RUN, FLOOR1_Z),
        (STAIR_SX1, FLOOR1_Z),
        (STAIR_SX1, FLOOR0_Z),
    ]
    stair_pts = [(px, py, pz) for py in (STAIR_SY0, STAIR_SY1) for (px, pz) in stair_profile]
    prop_lib.add_col_hull("stairs", stair_pts, surface="wood")

    # Solid convex triangular attic roof prism (6 unique vertices)
    base_z = CEIL_Z
    y_base = (HALF_Y + OVERHANG) - max(0.0, base_z - EAVE_Z) / TAN_PITCH
    roof_pts = []
    for rx in (-HALF_X - OVERHANG, HALF_X + OVERHANG):
        roof_pts.append((rx, -y_base, base_z))
        roof_pts.append((rx, y_base, base_z))
        roof_pts.append((rx, 0.0, RIDGE_Z))
    prop_lib.add_col_hull("attic", roof_pts, surface="roof")

    # Solid convex chimney box
    prop_lib.add_col_box(
        "chimney",
        (CHIMNEY_X, CHIMNEY_Y, 0.5 * (340.0 + CHIMNEY_TOP_Z)),
        (2.0 * CHIMNEY_HALF, 2.0 * CHIMNEY_HALF, CHIMNEY_TOP_Z - 340.0),
        surface="",
    )

    # Finalize one merged mesh object per material (6 render primitives total!)
    for acc in (acc_plaster, acc_stone, acc_roof, acc_timber, acc_trim, acc_floor):
        acc.finalize()


def build_house_lod1(manifest: dict[str, dict]) -> None:
    """Build closed exterior shell LOD1 with zero collision nodes (~20-35% of LOD0 triangles)."""
    mats = create_materials(manifest, lod1=True)
    acc_plaster = MaterialMeshAccumulator("house_lod1_plaster", mats["plaster"])
    acc_stone = MaterialMeshAccumulator("house_lod1_stone", mats["stone"])
    acc_roof = MaterialMeshAccumulator("house_lod1_roof", mats["roof"])
    acc_timber = MaterialMeshAccumulator("house_lod1_timber", mats["timber"])
    acc_trim = MaterialMeshAccumulator("house_lod1_trim", mats["trim"])

    # Proud stone plinth base block (Z = -24..28) + main plaster body cleanly seated on top (Z = 28..304)
    acc_stone.add_box(-HALF_X - 4.0, HALF_X + 4.0, -HALF_Y - 4.0, HALF_Y + 4.0, SINK_Z, 28.0, units_per_tile=96.0)
    acc_plaster.add_box(-HALF_X, HALF_X, -HALF_Y, HALF_Y, 28.0, WALL_TOP_Z, units_per_tile=128.0)

    # Belt course + full upper-storey & gable Fachwerk framing so LOD1 reads identically at distance
    acc_timber.add_box(-HALF_X - 6.0, HALF_X + 6.0, -HALF_Y - 6.0, HALF_Y + 6.0, 146.0, 161.0, units_per_tile=96.0, rot90=True)
    for along_x, out_sign, t_outer, u_min, u_max, openings in [
        (True, -1.0, -HALF_Y, -HALF_X, HALF_X, FRONT_OPENINGS),
        (True, 1.0, HALF_Y, -HALF_X, HALF_X, REAR_OPENINGS),
        (False, -1.0, -HALF_X, -HALF_Y, HALF_Y, LEFT_OPENINGS),
        (False, 1.0, HALF_X, -HALF_Y, HALF_Y, RIGHT_OPENINGS),
    ]:
        upper_wins = [(cu, w, oz0, oz1) for _, cu, w, oz0, oz1 in openings if oz0 >= FLOOR1_Z]
        build_fachwerk_upper_wall(
            acc_timber,
            along_x=along_x,
            out_sign=out_sign,
            t_outer=t_outer,
            u_min=u_min,
            u_max=u_max,
            upper_windows=upper_wins,
        )
    build_gable_fachwerk(acc_timber, x_outer=-HALF_X, out_sign=-1.0)
    build_gable_fachwerk(acc_timber, x_outer=HALF_X, out_sign=1.0)

    # Dark blind window/doorway panels on exterior faces so opening rhythm reads cleanly at LOD1 distance
    lod1_panels = [
        (True, -1.0, -HALF_Y, FRONT_OPENINGS),
        (True, 1.0, HALF_Y, REAR_OPENINGS),
        (False, -1.0, -HALF_X, LEFT_OPENINGS),
        (False, 1.0, HALF_X, RIGHT_OPENINGS),
    ]
    for along_x, out_sign, t_outer, openings in lod1_panels:
        for kind, cu, w, oz0, oz1 in openings:
            t0 = t_outer
            t1 = t_outer + out_sign * (4.8 if kind == "door" else 2.5)
            acc_trim.add_box(
                *wall_box_coords(along_x, cu - 0.5 * w, cu + 0.5 * w, t0, t1, oz0, oz1),
                units_per_tile=96.0,
            )

    # Simplified gable roof + chimney
    build_roof_and_chimney(acc_roof, acc_plaster, acc_timber, acc_trim, acc_stone, lod1=True)

    for acc in (acc_plaster, acc_stone, acc_roof, acc_timber, acc_trim):
        acc.finalize()


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # --- LOD0 build, preview render (with temporary preview textures), and clean GLB export ---
    prop_lib.reset_scene()
    build_house_lod0(manifest)

    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )

    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # --- LOD1 build and clean GLB export (zero col_* nodes) ---
    prop_lib.reset_scene()
    build_house_lod1(manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
