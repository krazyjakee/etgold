#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: cottage.

Authentic WWII 1-storey Central European stone-and-timber village cottage
matching Iron Valley concept art (02, 05, 08), reference.png, and the exact
`props.rs` cottage footprint/openings.

Coordinate system: id Tech 3 Z-up (32 units = 1 m), ground origin at Z = 0,
front facade facing -Y, roof ridge along X, plinth sunk to Z = -24u.

Target dimensions: 432 x 368 x 315u above ground (eaves X: -216..+216,
Y: -184..+184, plinth Z: -24..0, chimney crown Z: 315u).

Palette (concept art 01 / 09): ochre lime plaster walls (`egypt_walls_sd/stucco03`), dark timber
lintels and frames, light dressed-stone plinth + corner quoins (`castle_wall/castle_c17`), and the
shared original red clay-tile roof (`../_shared/textures/clay_roof_*`).

Interior: plaster partition at x = -24..-16 (door y = -84..+4) splitting a west room
(x -176..-24, front door) from an east room (x -16..+176, side door), plus a stone hearth with a
full-height chimney breast against the rear wall of the west room (x -152..-88, y 112..144).

Usage:
    blender --background --python maps/iron_valley/props/cottage/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/cottage/textures.json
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
WALL_HALF_X = 192.0       # Outer walls X: -192 .. +192 (384u)
WALL_HALF_Y = 160.0       # Outer walls Y: -160 .. +160 (320u)
WALL_T = 16.0             # 16u thick stone rubble masonry walls
INNER_X = WALL_HALF_X - WALL_T   # 176u
INNER_Y = WALL_HALF_Y - WALL_T   # 144u

OVERHANG_X = 24.0         # Gable overhang -> X: -216 .. +216 (432u)
OVERHANG_Y = 24.0         # Eave overhang  -> Y: -184 .. +184 (368u)
EAVE_HALF_X = WALL_HALF_X + OVERHANG_X  # 216u
EAVE_HALF_Y = WALL_HALF_Y + OVERHANG_Y  # 184u

PLINTH_Z0 = -24.0         # Sunk foundation skirt for sloped valley terrain
SUBGRADE_TOP_Z = -2.0     # Top of solid sub-grade foundation block (below Z=0 to prevent z-fighting)
FLOOR_Z = 4.0             # Enterable interior plank floor surface (4u above Z=0 avoids terrain z-fighting)
PLINTH_TOP_Z = 18.0       # Above-ground dark stone plinth skirt top
PLINTH_CAP_Z = 21.0       # Chamfered plinth water-table cap top
WALL_TOP_Z = 152.0        # Top of perimeter stone walls
CEILING_Z0 = 148.0        # Interior ceiling plank underside

PITCH_DEG = 42.0
PITCH_RAD = math.radians(PITCH_DEG)
TAN_P = math.tan(PITCH_RAD)
SIN_P = math.sin(PITCH_RAD)
COS_P = math.cos(PITCH_RAD)

# Roof outer shingle surface passes cleanly above wall top (|y| = WALL_HALF_Y, z = WALL_TOP_Z + 1.0)
# so perimeter stone walls never poke through the shingle deck
ROOF_WALL_Z = WALL_TOP_Z + 1.0                    # 153.0u at |y| = 160
RIDGE_Z = ROOF_WALL_Z + WALL_HALF_Y * TAN_P       # ~297.065u
EAVE_Z = ROOF_WALL_Z - OVERHANG_Y * TAN_P         # ~131.390u
ROOF_THICK = 7.0                                  # Perpendicular thickness of roof slab

# Chimney centered at (-120, 40) on the left-rear roof slope
CHIM_X = -120.0
CHIM_Y = 40.0
CHIM_HALF = 18.0                                  # 36 x 36u masonry shaft
CHIM_TOP_Z = 315.0                                # Exact 315u above-ground target height

# Exact openings matching props.rs cottage_spec() (shifted cleanly by FLOOR_Z = 4.0)
# Front (-Y): door x=-96 (80w x 112h), window x=+80 (72w, Z=48..116)
FRONT_DOOR = (-136.0, -56.0, FLOOR_Z, FLOOR_Z + 112.0)
FRONT_WIN = (44.0, 116.0, FLOOR_Z + 44.0, FLOOR_Z + 112.0)
# Rear (+Y): window x=+60 (64w, Z=48..116)
REAR_WIN = (28.0, 92.0, FLOOR_Z + 44.0, FLOOR_Z + 112.0)
# Left (-X): window y=0 (64w, Z=48..116)
LEFT_WIN = (-32.0, 32.0, FLOOR_Z + 44.0, FLOOR_Z + 112.0)
# Right (+X): side door y=+30 (80w x 112h)
RIGHT_DOOR = (-10.0, 70.0, FLOOR_Z, FLOOR_Z + 112.0)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


class MaterialMeshAccumulator:
    """Accumulates procedural parts into a single BMesh per material to keep render_primitives low."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_box_uv_to_faces(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        units_u: float = 128.0,
        units_v: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        inv_u = 1.0 / max(1e-4, float(units_u))
        inv_v = 1.0 / max(1e-4, float(units_v))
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
                    u, v = co.y * inv_u + ou, co.z * inv_v + ov
                else:
                    u, v = co.x * inv_u + ou, co.z * inv_v + ov
                if rot90:
                    u, v = v, u
                loop[self.uv_layer].uv = (u, v)

    def _apply_local_uv_to_faces(
        self,
        faces: list[bmesh.types.BMFace],
        origin: Vector,
        axis_u: Vector,
        axis_v: Vector,
        *,
        units_u: float = 96.0,
        units_v: float = 96.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
    ) -> None:
        """Project UVs onto explicit orthogonal (axis_u, axis_v) directions (ideal for roof slopes & angled beams)."""
        inv_u = 1.0 / max(1e-4, float(units_u))
        inv_v = 1.0 / max(1e-4, float(units_v))
        ou, ov = uv_offset
        for face in faces:
            for loop in face.loops:
                d = loop.vert.co - origin
                u = d.dot(axis_u) * inv_u + ou
                v = d.dot(axis_v) * inv_v + ov
                loop[self.uv_layer].uv = (u, v)

    def _merge_temp(
        self,
        tmp: bmesh.BMesh,
        *,
        units_u: float = 128.0,
        units_v: float | None = None,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
        local_uv: tuple[Vector, Vector, Vector] | None = None,
    ) -> None:
        if units_v is None:
            units_v = units_u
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
        if local_uv is not None:
            orig, au, av = local_uv
            self._apply_local_uv_to_faces(
                new_faces,
                orig,
                au,
                av,
                units_u=units_u,
                units_v=units_v,
                uv_offset=uv_offset,
            )
        else:
            self._apply_box_uv_to_faces(
                new_faces,
                units_u=units_u,
                units_v=units_v,
                uv_offset=uv_offset,
                rot90=rot90,
            )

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
        units_u: float = 128.0,
        units_v: float | None = None,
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
        self._merge_temp(
            tmp,
            units_u=units_u,
            units_v=units_v,
            uv_offset=uv_offset,
            rot90=rot90,
        )

    def add_oriented_box(
        self,
        center: Vector,
        axis_x: Vector,
        axis_y: Vector,
        axis_z: Vector,
        size: tuple[float, float, float],
        *,
        bevel_width: float = 0.0,
        units_u: float = 96.0,
        units_v: float | None = None,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        use_local_uv: bool = True,
        uv_origin: Vector | None = None,
    ) -> None:
        """Create an oriented box along orthonormal right-handed basis (axis_x, axis_y, axis_z)."""
        sx, sy, sz = size
        if sx < 1e-4 or sy < 1e-4 or sz < 1e-4:
            return
        tmp = bmesh.new()
        bmesh.ops.create_cube(tmp, size=1.0)
        bmesh.ops.transform(tmp, matrix=Matrix.Diagonal((sx, sy, sz, 1.0)), verts=tmp.verts)
        if bevel_width > 0.0:
            bmesh.ops.bevel(
                tmp,
                geom=list(tmp.edges),
                offset=float(bevel_width),
                segments=1,
                affect="EDGES",
                clamp_overlap=True,
            )
        ax = axis_x.normalized()
        ay = axis_y.normalized()
        az = axis_z.normalized()
        m = Matrix(
            (
                (ax.x, ay.x, az.x, center.x),
                (ax.y, ay.y, az.y, center.y),
                (ax.z, ay.z, az.z, center.z),
                (0.0, 0.0, 0.0, 1.0),
            )
        )
        bmesh.ops.transform(tmp, matrix=m, verts=tmp.verts)
        local_uv = (uv_origin if uv_origin is not None else center, ax, ay) if use_local_uv else None
        self._merge_temp(
            tmp,
            units_u=units_u,
            units_v=units_v,
            uv_offset=uv_offset,
            local_uv=local_uv,
        )

    def add_prism(
        self,
        verts_3d: Sequence[Sequence[float]],
        faces_idx: Sequence[Sequence[int]],
        *,
        units_u: float = 128.0,
        units_v: float | None = None,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        tmp = bmesh.new()
        bverts = [tmp.verts.new((float(v[0]), float(v[1]), float(v[2]))) for v in verts_3d]
        tmp.verts.ensure_lookup_table()
        for fidx in faces_idx:
            tmp.faces.new([bverts[i] for i in fidx])
        self._merge_temp(
            tmp,
            units_u=units_u,
            units_v=units_v,
            uv_offset=uv_offset,
            rot90=rot90,
        )

    def add_beam_between(
        self,
        p0: Vector,
        p1: Vector,
        width: float,
        depth: float,
        up_hint: Vector,
        *,
        bevel_width: float = 0.4,
        units_u: float = 96.0,
        units_v: float = 96.0,
        uv_offset: tuple[float, float] = (0.08, 0.15),
    ) -> None:
        """Create a timber beam running cleanly from p0 to p1 with grain along the beam axis."""
        vec = p1 - p0
        length = vec.length
        if length < 1e-3:
            return
        ax = vec / length
        az = up_hint.normalized()
        ay = az.cross(ax)
        if ay.length < 1e-4:
            ay = Vector((0.0, 0.0, 1.0)).cross(ax)
        ay.normalize()
        az = ax.cross(ay).normalized()
        center = 0.5 * (p0 + p1)
        self.add_oriented_box(
            center,
            ax,
            ay,
            az,
            (length, width, depth),
            bevel_width=bevel_width,
            units_u=units_u,
            units_v=units_v,
            uv_offset=uv_offset,
            use_local_uv=True,
            uv_origin=p0,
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


def make_materials(
    preview_manifest: dict[str, dict], *, lod1: bool = False
) -> dict[str, bpy.types.Material]:
    return {
        "wall": prop_lib.make_vfs_material(
            "textures/egypt_walls_sd/stucco03",
            fallback_srgb=(0.5883, 0.5088, 0.3924),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "stone": prop_lib.make_vfs_material(
            "textures/castle_wall/castle_c17",
            fallback_srgb=(0.3147, 0.3199, 0.3047),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "roof": prop_lib.make_original_material(
            "iv_clay_roof",
            SHARED_TEX / "clay_roof_albedo.jpg",
            normal_path=None if lod1 else SHARED_TEX / "clay_roof_n.jpg",
            roughness=0.82,
        ),
        "timber": prop_lib.make_vfs_material(
            "textures/wood/wood_m06a",
            fallback_srgb=(0.1479, 0.101, 0.0719),
            roughness=0.86,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "planks": prop_lib.make_vfs_material(
            "textures/wood/wood_m02",
            fallback_srgb=(0.1927, 0.1549, 0.1237),
            roughness=0.85,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
    }


def _wall_boxes_around_openings(
    u0: float,
    u1: float,
    z0: float,
    z1: float,
    openings: Sequence[tuple[float, float, float, float]],
) -> list[tuple[float, float, float, float]]:
    """Decompose a rectangular wall span [u0..u1] x [z0..z1] into clean non-overlapping boxes around openings."""
    cuts = [u0, u1]
    for oa, ob, _, _ in openings:
        cuts.append(max(u0, min(u1, oa)))
        cuts.append(max(u0, min(u1, ob)))
    cuts.sort()
    dedup: list[float] = []
    for c in cuts:
        if not dedup or abs(c - dedup[-1]) > 0.25:
            dedup.append(c)

    out: list[tuple[float, float, float, float]] = []
    for i in range(len(dedup) - 1):
        a, b = dedup[i], dedup[i + 1]
        mid = 0.5 * (a + b)
        covering = sorted(
            (max(z0, oz0), min(z1, oz1))
            for oa, ob, oz0, oz1 in openings
            if oa <= mid <= ob
        )
        z = z0
        for oz0, oz1 in covering:
            if oz0 - z > 0.5:
                out.append((a, b, z, oz0))
            z = max(z, oz1)
        if z1 - z > 0.5:
            out.append((a, b, z, z1))
    return out


def _add_wall_piece(
    acc: MaterialMeshAccumulator,
    along_x: bool,
    u0: float,
    u1: float,
    t0: float,
    t1: float,
    z0: float,
    z1: float,
    *,
    units_u: float = 128.0,
    units_v: float = 128.0,
    bevel_width: float = 0.0,
    uv_offset: tuple[float, float] = (0.0, 0.0),
    rot90: bool = False,
) -> None:
    if along_x:
        acc.add_box(
            u0, u1, t0, t1, z0, z1,
            bevel_width=bevel_width,
            units_u=units_u,
            units_v=units_v,
            uv_offset=uv_offset,
            rot90=rot90,
        )
    else:
        acc.add_box(
            t0, t1, u0, u1, z0, z1,
            bevel_width=bevel_width,
            units_u=units_u,
            units_v=units_v,
            uv_offset=uv_offset,
            rot90=rot90,
        )


def _add_door_trim(
    acc_timber: MaterialMeshAccumulator,
    acc_stone: MaterialMeshAccumulator,
    *,
    along_x: bool,
    u_a: float,
    u_b: float,
    z_bot: float,
    z_top: float,
    t_out: float,
    t_in: float,
    out_sign: float,
) -> None:
    """Build heavy timber door jambs, overhanging lintel, interior head beam, and stepped stone doorstep."""
    t_lo = min(t_out, t_in)
    t_hi = max(t_out, t_in)
    jamb_w = 5.0
    # Left and right recessed heavy timber jamb posts (stay strictly outside clear [u_a..u_b])
    for ja, jb in ((u_a - jamb_w, u_a), (u_b, u_b + jamb_w)):
        _add_wall_piece(
            acc_timber, along_x,
            ja, jb,
            t_lo - 1.5, t_hi + 1.5,
            z_bot, z_top,
            bevel_width=0.0,
            units_u=96.0, units_v=96.0,
            uv_offset=(0.12, 0.0),
            rot90=True,
        )
    # Massive overhanging dark timber lintel beam above door (Z = z_top .. z_top + 13)
    lintel_ext = 13.0
    lintel_t0 = t_lo - (4.5 if out_sign < 0 else 2.0)
    lintel_t1 = t_hi + (4.5 if out_sign > 0 else 2.0)
    _add_wall_piece(
        acc_timber, along_x,
        u_a - lintel_ext, u_b + lintel_ext,
        lintel_t0, lintel_t1,
        z_top, z_top + 13.0,
        bevel_width=0.8,
        units_u=112.0, units_v=96.0,
        uv_offset=(0.05, 0.15),
    )
    # Stone threshold & stepped doorstep apron outside doorway (top at FLOOR_Z=4.0, lower step at Z=2.6)
    step_ext = 5.5
    plinth_proud = 3.5
    step_out_plinth = t_out + out_sign * plinth_proud
    step_out_mid = t_out + out_sign * 10.0
    step_out_far = t_out + out_sign * 17.0

    # Doorway threshold slab inside wall opening (cleanly between jambs, resting on SUBGRADE_TOP_Z)
    _add_wall_piece(
        acc_stone, along_x,
        u_a - jamb_w, u_b + jamb_w,
        t_lo, t_hi,
        SUBGRADE_TOP_Z, z_bot,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Upper doorstep landing outside wall (Z = SUBGRADE_TOP_Z .. FLOOR_Z, cleanly abutting plinth skirt)
    _add_wall_piece(
        acc_stone, along_x,
        u_a - step_ext, u_b + step_ext,
        min(t_out, step_out_mid), max(t_out, step_out_mid),
        SUBGRADE_TOP_Z, z_bot,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Sub-grade foundation skirt under exterior doorstep portion extending past plinth_proud
    _add_wall_piece(
        acc_stone, along_x,
        u_a - step_ext, u_b + step_ext,
        min(step_out_plinth, step_out_mid), max(step_out_plinth, step_out_mid),
        PLINTH_Z0, SUBGRADE_TOP_Z,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Lower outer stone step tread (Z = PLINTH_Z0 .. 2.6 -> > 2.5u avoids terrain Z=0 z-fighting!)
    _add_wall_piece(
        acc_stone, along_x,
        u_a - step_ext - 3.0, u_b + step_ext + 3.0,
        min(step_out_mid, step_out_far), max(step_out_mid, step_out_far),
        PLINTH_Z0, 2.6,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )


def _add_window_trim_and_shutters(
    acc_timber: MaterialMeshAccumulator,
    acc_stone: MaterialMeshAccumulator,
    acc_planks: MaterialMeshAccumulator,
    *,
    along_x: bool,
    u_a: float,
    u_b: float,
    z_bot: float,
    z_top: float,
    t_out: float,
    t_in: float,
    out_sign: float,
) -> None:
    """Build timber window frame, lintel, stone sill, slim cross-mullions, and open Z-braced plank shutters."""
    t_lo = min(t_out, t_in)
    t_hi = max(t_out, t_in)
    t_mid = 0.5 * (t_lo + t_hi)
    frame_w = 4.0

    # Side jambs (strictly outside clear [u_a..u_b])
    for ja, jb in ((u_a - frame_w, u_a), (u_b, u_b + frame_w)):
        _add_wall_piece(
            acc_timber, along_x,
            ja, jb,
            t_lo - 1.0, t_hi + 1.0,
            z_bot, z_top,
            bevel_width=0.0,
            units_u=96.0, units_v=96.0,
            uv_offset=(0.1, 0.0),
            rot90=True,
        )
    # Top head frame piece (stops cleanly at z_top + 2.0 matching wall cutout top)
    _add_wall_piece(
        acc_timber, along_x,
        u_a - frame_w, u_b + frame_w,
        t_lo - 1.0, t_hi + 1.0,
        z_top, z_top + 2.0,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Heavy protruding dark timber lintel above window
    lintel_ext = 11.0
    lintel_t0 = t_lo - (4.0 if out_sign < 0 else 1.8)
    lintel_t1 = t_hi + (4.0 if out_sign > 0 else 1.8)
    _add_wall_piece(
        acc_timber, along_x,
        u_a - lintel_ext, u_b + lintel_ext,
        lintel_t0, lintel_t1,
        z_top + 1.0, z_top + 12.5,
        bevel_width=0.7,
        units_u=112.0, units_v=96.0,
        uv_offset=(0.06, 0.15),
    )
    # Protruding beveled dressed-stone window sill below window
    sill_ext = 7.0
    sill_t0 = t_lo - (5.0 if out_sign < 0 else 2.0)
    sill_t1 = t_hi + (5.0 if out_sign > 0 else 2.0)
    _add_wall_piece(
        acc_stone, along_x,
        u_a - sill_ext, u_b + sill_ext,
        sill_t0, sill_t1,
        z_bot - 7.5, z_bot,
        bevel_width=0.8,
        units_u=96.0, units_v=96.0,
    )
    # Slim recessed timber cross-mullion & transom (render-only, transom split cleanly around mullion!)
    u_mid = 0.5 * (u_a + u_b)
    z_mid = z_bot + 0.56 * (z_top - z_bot)
    _add_wall_piece(
        acc_timber, along_x,
        u_mid - 1.3, u_mid + 1.3,
        t_mid - 1.6, t_mid + 1.6,
        z_bot, z_top,
        units_u=64.0, units_v=64.0,
        rot90=True,
    )
    for ta, tb in ((u_a, u_mid - 1.3), (u_mid + 1.3, u_b)):
        _add_wall_piece(
            acc_timber, along_x,
            ta, tb,
            t_mid - 1.4, t_mid + 1.4,
            z_mid - 1.3, z_mid + 1.3,
            units_u=64.0, units_v=64.0,
        )

    # Rustic open plank shutters mounted flat against the exterior wall on both sides of the window
    win_w = u_b - u_a
    shutter_w = min(30.0, win_w * 0.44)
    shutter_t0 = t_out + out_sign * 0.5
    shutter_t1 = t_out + out_sign * 3.5
    brace_t0 = t_out + out_sign * 3.5
    brace_t1 = t_out + out_sign * 5.0

    for side in (-1.0, 1.0):
        if side < 0:
            su0 = u_a - frame_w - 1.0 - shutter_w
            su1 = u_a - frame_w - 1.0
        else:
            su0 = u_b + frame_w + 1.0
            su1 = u_b + frame_w + 1.0 + shutter_w

        # Main vertical-grain shutter plank panel (using wood_m02 rotated 90 deg)
        _add_wall_piece(
            acc_planks, along_x,
            su0, su1,
            min(shutter_t0, shutter_t1), max(shutter_t0, shutter_t1),
            z_bot + 0.5, z_top - 0.5,
            bevel_width=0.0,
            units_u=128.0, units_v=256.0,
            rot90=True,
        )
        # Upper and lower horizontal timber ledges on shutter face
        for lz0, lz1 in ((z_bot + 7.0, z_bot + 13.0), (z_top - 13.0, z_top - 7.0)):
            _add_wall_piece(
                acc_timber, along_x,
                su0 + 1.0, su1 - 1.0,
                min(brace_t0, brace_t1), max(brace_t0, brace_t1),
                lz0, lz1,
                bevel_width=0.0,
                units_u=64.0, units_v=64.0,
            )
        # Diagonal Z-brace bar across shutter face (ends tucked cleanly between horizontal ledges)
        t_brace_c = 0.5 * (brace_t0 + brace_t1)
        if side < 0:
            u_lo_pt, u_hi_pt = su1 - 3.5, su0 + 3.5
        else:
            u_lo_pt, u_hi_pt = su0 + 3.5, su1 - 3.5
        if along_x:
            p0 = Vector((u_lo_pt, t_brace_c, z_bot + 15.0))
            p1 = Vector((u_hi_pt, t_brace_c, z_top - 15.0))
            up_h = Vector((0.0, out_sign, 0.0))
        else:
            p0 = Vector((t_brace_c, u_lo_pt, z_bot + 15.0))
            p1 = Vector((t_brace_c, u_hi_pt, z_top - 15.0))
            up_h = Vector((out_sign, 0.0, 0.0))
        acc_timber.add_beam_between(
            p0, p1,
            width=4.0, depth=1.5,
            up_hint=up_h,
            bevel_width=0.0,
            units_u=64.0, units_v=64.0,
        )


def _add_corner_quoins(acc_stone: MaterialMeshAccumulator) -> None:
    """Build single-block alternating long-and-short dressed stone corner quoins (zero coplanar overlap!)."""
    n_courses = 7
    z_start = PLINTH_CAP_Z + 0.5
    z_end = WALL_TOP_Z - 14.0  # Stops cleanly below eave purlin (138.5) and gable tie-beam (144.0)
    course_h = (z_end - z_start) / n_courses
    proud = 3.0

    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            for idx in range(n_courses):
                cz0 = z_start + idx * course_h + 0.6
                cz1 = z_start + (idx + 1) * course_h - 0.6
                # Authentic dressed masonry: one single rectangular block per course alternating long-X / long-Y
                len_x = 26.0 if (idx % 2 == 0) else 15.0
                len_y = 15.0 if (idx % 2 == 0) else 26.0

                ox = sx * (WALL_HALF_X + proud)
                oy = sy * (WALL_HALF_Y + proud)
                ix = sx * (WALL_HALF_X - len_x)
                iy = sy * (WALL_HALF_Y - len_y)

                acc_stone.add_box(
                    min(ox, ix), max(ox, ix),
                    min(oy, iy), max(oy, iy),
                    cz0, cz1,
                    bevel_width=0.0,
                    units_u=96.0, units_v=96.0,
                    uv_offset=(0.17 * idx, 0.13 * idx),
                )


def _add_plinth_band(acc_stone: MaterialMeshAccumulator, *, lod1: bool = False) -> None:
    """Build sunk dark stone foundation plinth wrapping all 4 walls, interrupted cleanly at doorways."""
    proud = 3.5
    cap_proud = proud - 1.0
    # Sub-grade solid foundation block beneath walls (Z = -24 .. -2.0) so sloped terrain never shows gaps
    # Top at -2.0 avoids Z=0 terrain z-fighting and cleanly supports walls/floor/plinth skirts above it.
    acc_stone.add_box(
        -(WALL_HALF_X + proud), WALL_HALF_X + proud,
        -(WALL_HALF_Y + proud), WALL_HALF_Y + proud,
        PLINTH_Z0, SUBGRADE_TOP_Z,
        units_u=112.0, units_v=112.0,
    )

    if lod1:
        # 4 exterior plinth skirt bands strictly outside wall shell, cleanly abutted and split at doors
        for xa, xb in ((-(WALL_HALF_X + proud), FRONT_DOOR[0] - 5.5), (FRONT_DOOR[1] + 5.5, WALL_HALF_X + proud)):
            acc_stone.add_box(
                xa, xb, -(WALL_HALF_Y + proud), -WALL_HALF_Y,
                SUBGRADE_TOP_Z, PLINTH_CAP_Z, units_u=112.0, units_v=112.0,
            )
        acc_stone.add_box(
            -(WALL_HALF_X + proud), WALL_HALF_X + proud,
            WALL_HALF_Y, WALL_HALF_Y + proud,
            SUBGRADE_TOP_Z, PLINTH_CAP_Z, units_u=112.0, units_v=112.0,
        )
        acc_stone.add_box(
            -(WALL_HALF_X + proud), -WALL_HALF_X,
            -WALL_HALF_Y, WALL_HALF_Y,
            SUBGRADE_TOP_Z, PLINTH_CAP_Z, units_u=112.0, units_v=112.0,
        )
        for ya, yb in ((-WALL_HALF_Y, RIGHT_DOOR[0] - 5.5), (RIGHT_DOOR[1] + 5.5, WALL_HALF_Y)):
            acc_stone.add_box(
                WALL_HALF_X, WALL_HALF_X + proud, ya, yb,
                SUBGRADE_TOP_Z, PLINTH_CAP_Z, units_u=112.0, units_v=112.0,
            )
        return

    # Front (-Y) plinth skirt split around front door [-141.5 .. -50.5] (strictly outside wall face!)
    for xa, xb in ((-(WALL_HALF_X + proud), FRONT_DOOR[0] - 5.5), (FRONT_DOOR[1] + 5.5, WALL_HALF_X + proud)):
        acc_stone.add_box(
            xa, xb,
            -(WALL_HALF_Y + proud), -WALL_HALF_Y,
            SUBGRADE_TOP_Z, PLINTH_TOP_Z,
            bevel_width=0.0,
            units_u=112.0, units_v=112.0,
        )
        cxa = -(WALL_HALF_X + cap_proud) if xa < -WALL_HALF_X else xa
        cxb = (WALL_HALF_X + cap_proud) if xb > WALL_HALF_X else xb
        acc_stone.add_box(
            cxa, cxb,
            -(WALL_HALF_Y + cap_proud), -WALL_HALF_Y,
            PLINTH_TOP_Z, PLINTH_CAP_Z,
            bevel_width=0.0,
            units_u=112.0, units_v=112.0,
        )

    # Rear (+Y) continuous plinth skirt
    acc_stone.add_box(
        -(WALL_HALF_X + proud), WALL_HALF_X + proud,
        WALL_HALF_Y, WALL_HALF_Y + proud,
        SUBGRADE_TOP_Z, PLINTH_TOP_Z,
        bevel_width=0.0,
        units_u=112.0, units_v=112.0,
    )
    acc_stone.add_box(
        -(WALL_HALF_X + cap_proud), WALL_HALF_X + cap_proud,
        WALL_HALF_Y, WALL_HALF_Y + cap_proud,
        PLINTH_TOP_Z, PLINTH_CAP_Z,
        bevel_width=0.0,
        units_u=112.0, units_v=112.0,
    )

    # Left (-X) continuous plinth skirt cleanly fitted between front and rear skirts
    acc_stone.add_box(
        -(WALL_HALF_X + proud), -WALL_HALF_X,
        -WALL_HALF_Y, WALL_HALF_Y,
        SUBGRADE_TOP_Z, PLINTH_TOP_Z,
        bevel_width=0.0,
        units_u=112.0, units_v=112.0,
    )
    acc_stone.add_box(
        -(WALL_HALF_X + cap_proud), -WALL_HALF_X,
        -WALL_HALF_Y, WALL_HALF_Y,
        PLINTH_TOP_Z, PLINTH_CAP_Z,
        bevel_width=0.0,
        units_u=112.0, units_v=112.0,
    )

    # Right (+X) plinth skirt split around side door [-15.5 .. +75.5]
    for ya, yb in ((-WALL_HALF_Y, RIGHT_DOOR[0] - 5.5), (RIGHT_DOOR[1] + 5.5, WALL_HALF_Y)):
        acc_stone.add_box(
            WALL_HALF_X, WALL_HALF_X + proud,
            ya, yb,
            SUBGRADE_TOP_Z, PLINTH_TOP_Z,
            bevel_width=0.0,
            units_u=112.0, units_v=112.0,
        )
        acc_stone.add_box(
            WALL_HALF_X, WALL_HALF_X + cap_proud,
            ya, yb,
            PLINTH_TOP_Z, PLINTH_CAP_Z,
            bevel_width=0.0,
            units_u=112.0, units_v=112.0,
        )


def _add_gable_triangles_and_framing(
    acc_wall: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
    *,
    lod1: bool = False,
) -> None:
    """Build stone rubble gable triangles and iconic timber gable truss framing on -X and +X."""
    z_base = WALL_TOP_Z  # Starts cleanly on top of perimeter walls (zero coplanar overlap!)
    z_peak = RIDGE_Z - 6.0
    y_span = WALL_HALF_Y - 1.0

    for sx in (-1.0, 1.0):
        x_out = sx * WALL_HALF_X
        x_in = sx * INNER_X
        x0, x1 = min(x_out, x_in), max(x_out, x_in)
        verts = [
            (x0, -y_span, z_base),
            (x0, y_span, z_base),
            (x0, 0.0, z_peak),
            (x1, -y_span, z_base),
            (x1, y_span, z_base),
            (x1, 0.0, z_peak),
        ]
        faces = [
            (0, 2, 1),
            (3, 4, 5),
            (0, 1, 4, 3),
            (1, 2, 5, 4),
            (2, 0, 3, 5),
        ]
        acc_wall.add_prism(verts, faces, units_u=128.0, units_v=128.0)

        # Timber gable truss (tie-beam, king-post, diagonal braces) with staggered depths (zero overlap!)
        tie_t0 = x_out
        tie_t1 = x_out + sx * (4.0 if not lod1 else 3.8)
        acc_timber.add_box(
            min(tie_t0, tie_t1), max(tie_t0, tie_t1),
            -(WALL_HALF_Y + 2.5), WALL_HALF_Y + 2.5,
            WALL_TOP_Z - 7.5, WALL_TOP_Z + 4.0,
            bevel_width=0.0,
            units_u=112.0, units_v=96.0,
            uv_offset=(0.06, 0.14),
        )
        kp_t0 = x_out - sx * 0.6
        kp_t1 = x_out + sx * 3.2
        kp_hw = 6.5 if not lod1 else 6.0
        acc_timber.add_box(
            min(kp_t0, kp_t1), max(kp_t0, kp_t1),
            -kp_hw, kp_hw,
            WALL_TOP_Z + 4.0, RIDGE_Z - 12.0,
            bevel_width=0.0,
            units_u=96.0, units_v=96.0,
            rot90=True,
            uv_offset=(0.12, 0.0),
        )
        # Diagonal knee struts staggered cleanly behind king-post face and outside king-post width
        brace_depth = 2.4
        brace_x = x_out + sx * (0.5 * brace_depth)
        for sy in (-1.0, 1.0):
            p0 = Vector((brace_x, sy * (kp_hw + 0.5), WALL_TOP_Z + 10.0))
            y_hit = sy * 84.0
            z_hit = ROOF_WALL_Z + (WALL_HALF_Y - abs(y_hit)) * TAN_P - 10.0
            p1 = Vector((brace_x, y_hit, z_hit))
            acc_timber.add_beam_between(
                p0, p1,
                width=9.0, depth=brace_depth,
                up_hint=Vector((sx, 0.0, 0.0)),
                bevel_width=0.0,
                units_u=96.0, units_v=96.0,
            )


def _add_roof_and_eaves(
    acc_roof: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
    acc_planks: MaterialMeshAccumulator,
    *,
    lod1: bool = False,
) -> None:
    """Build steep 42-deg pitched shingle roof, tucked bargeboards, ridge beam, exposed rafter tails & soffits."""
    dz_slab = ROOF_THICK / COS_P  # Vertical thickness matching 7u perpendicular roof thickness

    # Roof slope UVs: U along X ridge, V decreasing down-slope (clay tile edges face the eaves)
    inv_u = 1.0 / 128.0
    inv_v = 1.0 / 128.0

    def _add_roof_prism(acc: MaterialMeshAccumulator, x0: float, x1: float, side: float, y_out: float, z_ridge_top: float, z_eave_top: float, dz: float) -> None:
        ye = side * y_out
        verts = [
            (x0, 0.0, z_ridge_top),
            (x0, ye, z_eave_top),
            (x0, ye, z_eave_top - dz),
            (x0, 0.0, z_ridge_top - dz),
            (x1, 0.0, z_ridge_top),
            (x1, ye, z_eave_top),
            (x1, ye, z_eave_top - dz),
            (x1, 0.0, z_ridge_top - dz),
        ]
        faces = [
            (0, 1, 2, 3),
            (4, 7, 6, 5),
            (0, 4, 5, 1),
            (1, 5, 6, 2),
            (2, 6, 7, 3),
            (3, 7, 4, 0),
        ]
        tmp = bmesh.new()
        bverts = [tmp.verts.new((float(v[0]), float(v[1]), float(v[2]))) for v in verts]
        tmp.verts.ensure_lookup_table()
        for fidx in faces:
            tmp.faces.new([bverts[i] for i in fidx])
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        vmap: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
        for v in tmp.verts:
            vmap[v] = acc.bm.verts.new(v.co)
        new_faces: list[bmesh.types.BMFace] = []
        for f in tmp.faces:
            try:
                new_faces.append(acc.bm.faces.new([vmap[v] for v in f.verts]))
            except ValueError:
                pass
        tmp.free()
        for face in new_faces:
            for loop in face.loops:
                co = loop.vert.co
                dy = abs(co.y)
                dz_r = max(0.0, z_ridge_top - co.z)
                slope_s = dy * COS_P + dz_r * SIN_P
                loop[acc.uv_layer].uv = (co.x * inv_u, -slope_s * inv_v)

    barge_inset = 1.5
    barge_w = 6.0
    barge_dz = 10.5 / COS_P

    for side in (-1.0, 1.0):
        eave_pt = Vector((0.0, side * EAVE_HALF_Y, EAVE_Z))
        ridge_pt = Vector((0.0, 0.0, RIDGE_Z))
        up_slope = (ridge_pt - eave_pt).normalized()
        normal = Vector((0.0, side * SIN_P, COS_P)).normalized()
        axis_x = up_slope.cross(normal).normalized()

        # Vertical-mitered shingle roof deck spanning exact ±EAVE_HALF_X, ±EAVE_HALF_Y (zero ridge overlap!)
        _add_roof_prism(
            acc_roof,
            -EAVE_HALF_X, EAVE_HALF_X,
            side, EAVE_HALF_Y,
            RIDGE_Z, EAVE_Z, dz_slab,
        )

        # Gable bargeboards tucked 1.5u inside shingle rake edge and cleanly below roof soffit!
        barge_y = EAVE_HALF_Y - barge_inset
        barge_eave_z = ROOF_WALL_Z - (OVERHANG_Y - barge_inset) * TAN_P - dz_slab - 0.5
        barge_ridge_z = RIDGE_Z - dz_slab - 0.5
        for sx in (-1.0, 1.0):
            bx0 = sx * (EAVE_HALF_X - barge_inset - barge_w) if sx > 0 else -(EAVE_HALF_X - barge_inset)
            bx1 = (EAVE_HALF_X - barge_inset) if sx > 0 else sx * (EAVE_HALF_X - barge_inset - barge_w)
            _add_roof_prism(
                acc_timber,
                bx0, bx1,
                side, barge_y,
                barge_ridge_z, barge_eave_z, barge_dz,
            )

        if lod1:
            continue

        # Horizontal timber eave wall-plate purlin tucked cleanly under roof deck along front/rear overhang
        eave_purlin_y = side * (WALL_HALF_Y + 4.0)
        acc_timber.add_box(
            -(EAVE_HALF_X - barge_inset - barge_w), EAVE_HALF_X - barge_inset - barge_w,
            eave_purlin_y - 4.0, eave_purlin_y + 4.0,
            ROOF_WALL_Z - 14.5, ROOF_WALL_Z - 7.5,
            bevel_width=0.0,
            units_u=112.0, units_v=64.0,
        )

        # Exposed dark timber rafter tails jutting under the overhanging eaves (9 per side!)
        for rx in (-176.0, -132.0, -88.0, -44.0, 0.0, 44.0, 88.0, 132.0, 176.0):
            r_in = Vector((rx, side * (WALL_HALF_Y - 2.0), ROOF_WALL_Z - 11.5))
            r_out = Vector((rx, side * (EAVE_HALF_Y - 4.5), EAVE_Z - 11.5))
            acc_timber.add_beam_between(
                r_in, r_out,
                width=6.5, depth=7.0,
                up_hint=normal,
                bevel_width=0.0,
                units_u=64.0, units_v=64.0,
            )

        # Timber eave soffit plank lining the underside of the overhang (cleanly 0.5u below roof underside)
        soff_in = Vector((0.0, side * WALL_HALF_Y, ROOF_WALL_Z - dz_slab - 2.0))
        soff_out = Vector((0.0, side * (EAVE_HALF_Y - 3.5), EAVE_Z - dz_slab - 2.0))
        soff_len = (soff_in - soff_out).length
        soff_c = 0.5 * (soff_in + soff_out)
        acc_planks.add_oriented_box(
            soff_c,
            axis_x,
            up_slope,
            normal,
            (2.0 * (EAVE_HALF_X - barge_inset - barge_w - 0.6), soff_len, 2.0),
            units_u=256.0,
            units_v=128.0,
            use_local_uv=True,
            uv_origin=soff_out,
        )

    # Bold ridge beam & saddle cap (inset 0.6u from ±EAVE_HALF_X to avoid coplanar end overlap with roof!)
    ridge_x = EAVE_HALF_X - 0.6
    if lod1:
        acc_roof.add_box(
            -ridge_x, ridge_x,
            -7.5, 7.5,
            RIDGE_Z - 4.0, RIDGE_Z + 4.5,
            units_u=96.0, units_v=96.0,
        )
    else:
        # Timber ridge beam spine extending cleanly near ±216u
        acc_timber.add_box(
            -ridge_x, ridge_x,
            -6.0, 6.0,
            RIDGE_Z - 4.0, RIDGE_Z + 5.0,
            bevel_width=0.8,
            units_u=112.0, units_v=64.0,
            uv_offset=(0.05, 0.14),
        )
        # Shingle saddle ridge cap plates hugging the ridge between the gable bargeboards
        acc_roof.add_box(
            -(EAVE_HALF_X - barge_inset - barge_w - 0.5), EAVE_HALF_X - barge_inset - barge_w - 0.5,
            -8.5, 8.5,
            RIDGE_Z - 5.0, RIDGE_Z + 3.5,
            bevel_width=0.8,
            units_u=96.0, units_v=96.0,
        )


def _add_chimney(acc_stone: MaterialMeshAccumulator, *, lod1: bool = False) -> None:
    """Build stout rectangular dark stone chimney at (-120, 40) with roof collar and corbeled hollow cap."""
    z_roof_at_chim = ROOF_WALL_Z + (WALL_HALF_Y - abs(CHIM_Y)) * TAN_P  # ~256.0u
    z_shaft_bot = WALL_TOP_Z + 0.5  # Starts cleanly above the ceiling deck top (keeps interior clear!)

    if lod1:
        acc_stone.add_box(
            CHIM_X - CHIM_HALF, CHIM_X + CHIM_HALF,
            CHIM_Y - CHIM_HALF, CHIM_Y + CHIM_HALF,
            z_roof_at_chim - 24.0, CHIM_TOP_Z - 6.0,
            units_u=96.0, units_v=96.0,
        )
        acc_stone.add_box(
            CHIM_X - CHIM_HALF - 4.0, CHIM_X + CHIM_HALF + 4.0,
            CHIM_Y - CHIM_HALF - 4.0, CHIM_Y + CHIM_HALF + 4.0,
            CHIM_TOP_Z - 6.0, CHIM_TOP_Z,
            units_u=96.0, units_v=96.0,
        )
        return

    # Main masonry chimney shaft rising cleanly through roof slope up to corbel base
    corbel_z0 = CHIM_TOP_Z - 12.0  # 303.0u
    corbel_z1 = CHIM_TOP_Z - 6.5   # 308.5u
    acc_stone.add_box(
        CHIM_X - CHIM_HALF, CHIM_X + CHIM_HALF,
        CHIM_Y - CHIM_HALF, CHIM_Y + CHIM_HALF,
        z_shaft_bot, corbel_z0,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Stepped base flashing shoulder where chimney exits the pitched roof
    acc_stone.add_box(
        CHIM_X - CHIM_HALF - 3.0, CHIM_X + CHIM_HALF + 3.0,
        CHIM_Y - CHIM_HALF - 3.0, CHIM_Y + CHIM_HALF + 3.0,
        z_roof_at_chim - 20.0, z_roof_at_chim + 8.0,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Lower stepped corbel ring (Z = 303 .. 308.5)
    acc_stone.add_box(
        CHIM_X - CHIM_HALF - 2.5, CHIM_X + CHIM_HALF + 2.5,
        CHIM_Y - CHIM_HALF - 2.5, CHIM_Y + CHIM_HALF + 2.5,
        corbel_z0, corbel_z1,
        bevel_width=0.0,
        units_u=96.0, units_v=96.0,
    )
    # Upper overhanging corbeled crown rim (Z = 308.5 .. 315.0) built hollow around recessed flue!
    rim_out = CHIM_HALF + 5.0   # 23u half -> 46x46u crown
    rim_in = CHIM_HALF - 6.0    # 12u half -> 24x24u open flue cavity
    # Front & rear crown coping bars
    acc_stone.add_box(
        CHIM_X - rim_out, CHIM_X + rim_out,
        CHIM_Y - rim_out, CHIM_Y - rim_in,
        corbel_z1, CHIM_TOP_Z,
        bevel_width=0.0,
        units_u=80.0, units_v=80.0,
    )
    acc_stone.add_box(
        CHIM_X - rim_out, CHIM_X + rim_out,
        CHIM_Y + rim_in, CHIM_Y + rim_out,
        corbel_z1, CHIM_TOP_Z,
        bevel_width=0.0,
        units_u=80.0, units_v=80.0,
    )
    # Left & right crown coping bars
    acc_stone.add_box(
        CHIM_X - rim_out, CHIM_X - rim_in,
        CHIM_Y - rim_in, CHIM_Y + rim_in,
        corbel_z1, CHIM_TOP_Z,
        bevel_width=0.0,
        units_u=80.0, units_v=80.0,
    )
    acc_stone.add_box(
        CHIM_X + rim_in, CHIM_X + rim_out,
        CHIM_Y - rim_in, CHIM_Y + rim_in,
        corbel_z1, CHIM_TOP_Z,
        bevel_width=0.0,
        units_u=80.0, units_v=80.0,
    )


def _add_interior_structure(
    acc_planks: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
) -> None:
    """Build enterable interior plank floor, plank ceiling, exposed dark timber joists, and wall-plate beams."""
    # Plank floor slab (Z = 0.0 .. FLOOR_Z = 4.0, cleanly separated from SUBGRADE_TOP_Z = -2.0!)
    acc_planks.add_box(
        -INNER_X, INNER_X,
        -INNER_Y, INNER_Y,
        0.0, FLOOR_Z,
        units_u=256.0, units_v=128.0,
    )
    # Plank ceiling deck under attic (Z = 148 .. 152, strictly inside walls -> zero coplanar wall overlap!)
    acc_planks.add_box(
        -INNER_X, INNER_X,
        -INNER_Y, INNER_Y,
        CEILING_Z0, WALL_TOP_Z,
        units_u=256.0, units_v=128.0,
    )
    # Five heavy exposed dark timber ceiling cross-beams cleanly abutted between wall-plate beams
    for bx in (-120.0, -60.0, 0.0, 60.0, 120.0):
        acc_timber.add_box(
            bx - 5.0, bx + 5.0,
            -(INNER_Y - 6.0), INNER_Y - 6.0,
            CEILING_Z0 - 10.0, CEILING_Z0,
            bevel_width=0.0,
            units_u=112.0, units_v=64.0,
            uv_offset=(0.06, 0.14),
        )
    # Interior perimeter ceiling wall-plate beams along -Y and +Y walls
    for sy in (-1.0, 1.0):
        y0 = -INNER_Y if sy < 0 else (INNER_Y - 6.0)
        y1 = (-INNER_Y + 6.0) if sy < 0 else INNER_Y
        acc_timber.add_box(
            -INNER_X, INNER_X,
            y0, y1,
            CEILING_Z0 - 8.0, CEILING_Z0,
            bevel_width=0.0,
            units_u=112.0, units_v=64.0,
        )
    # Subtle dark timber interior floor baseboard along solid interior wall corners
    for sx in (-1.0, 1.0):
        x0 = -INNER_X if sx < 0 else (INNER_X - 2.0)
        x1 = (-INNER_X + 2.0) if sx < 0 else INNER_X
        acc_timber.add_box(
            x0, x1,
            -INNER_Y, -INNER_Y + 24.0,
            FLOOR_Z, FLOOR_Z + 7.0,
            units_u=96.0, units_v=64.0,
        )
        acc_timber.add_box(
            x0, x1,
            INNER_Y - 24.0, INNER_Y,
            FLOOR_Z, FLOOR_Z + 7.0,
            units_u=96.0, units_v=64.0,
        )


# Interior partition (along Y) with one doorway, and the west-room hearth + chimney breast.
PART_X0, PART_X1 = -24.0, -16.0
PART_DOOR = (-84.0, 4.0)  # clear y span (88u) x 112u tall
HEARTH = (-152.0, -88.0, INNER_Y - 32.0, INNER_Y, FLOOR_Z, FLOOR_Z + 56.0)
BREAST = (-140.0, -100.0, INNER_Y - 22.0, INNER_Y, FLOOR_Z + 56.0, CEILING_Z0)


def _add_interior_partition(
    acc_wall: MaterialMeshAccumulator,
    acc_timber: MaterialMeshAccumulator,
    acc_stone: MaterialMeshAccumulator,
) -> None:
    """Plaster partition with a timber-cased doorway, plus a stone hearth & chimney breast (cover)."""
    hole = [(PART_DOOR[0], PART_DOOR[1], FLOOR_Z, FLOOR_Z + 112.0)]
    for a, b, za, zb in _wall_boxes_around_openings(-INNER_Y, INNER_Y, FLOOR_Z, CEILING_Z0, hole):
        acc_wall.add_box(PART_X0, PART_X1, a, b, za, zb, units_u=128.0, units_v=128.0)
    ya, yb = PART_DOOR
    for fx0, fx1 in ((PART_X0 - 2.0, PART_X0), (PART_X1, PART_X1 + 2.0)):
        for pa, pb in ((ya - 7.0, ya), (yb, yb + 7.0)):
            acc_timber.add_box(fx0, fx1, pa, pb, FLOOR_Z, FLOOR_Z + 112.0, units_u=96.0, units_v=96.0)
        acc_timber.add_box(
            fx0, fx1, ya - 7.0, yb + 7.0, FLOOR_Z + 112.0, FLOOR_Z + 121.0,
            units_u=96.0, units_v=96.0, rot90=True,
        )
    hx0, hx1, hy0, hy1, hz0, hz1 = HEARTH
    acc_stone.add_box(hx0, hx1, hy0, hy1, hz0, hz1, bevel_width=1.0, units_u=96.0, units_v=96.0)
    acc_timber.add_box(hx0 - 4.0, hx1 + 4.0, hy0 - 4.0, hy1, hz1, hz1 + 5.0, units_u=96.0, units_v=64.0)
    bx0, bx1, by0, by1, bz0, bz1 = BREAST
    acc_stone.add_box(bx0, bx1, by0, by1, bz0 + 5.0, bz1, units_u=96.0, units_v=96.0)


def _add_collision_hulls() -> None:
    """Create clean, non-overlapping convex col_* collision pieces matching exact clear openings."""
    def col_box_bounds(label: str, x0: float, x1: float, y0: float, y1: float, z0: float, z1: float, surface: str) -> None:
        sx, sy, sz = abs(x1 - x0), abs(y1 - y0), abs(z1 - z0)
        if min(sx, sy, sz) < 0.5:
            return
        prop_lib.add_col_box(
            label,
            (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)),
            (sx, sy, sz),
            surface=surface,
        )

    # 1. Walkable interior wooden plank floor slab (top at exact Z = 0.0)
    col_box_bounds("floor", -INNER_X, INNER_X, -INNER_Y, INNER_Y, PLINTH_Z0, FLOOR_Z, "wood")

    # 2. Flush stone doorstep thresholds outside both doorways (top at Z = 0.0 -> zero snagging)
    col_box_bounds(
        "step_front",
        FRONT_DOOR[0] - 8.0, FRONT_DOOR[1] + 8.0,
        -WALL_HALF_Y - 12.0, -WALL_HALF_Y,
        PLINTH_Z0, FLOOR_Z,
        "rubble",
    )
    col_box_bounds(
        "step_side",
        WALL_HALF_X, WALL_HALF_X + 12.0,
        RIGHT_DOOR[0] - 8.0, RIGHT_DOOR[1] + 8.0,
        PLINTH_Z0, FLOOR_Z,
        "rubble",
    )

    # 3. Four perimeter stone walls decomposed cleanly around exact clear openings
    wall_defs = [
        ("front", True, -WALL_HALF_X, WALL_HALF_X, -WALL_HALF_Y, -INNER_Y, [FRONT_DOOR, FRONT_WIN]),
        ("rear", True, -WALL_HALF_X, WALL_HALF_X, INNER_Y, WALL_HALF_Y, [REAR_WIN]),
        ("left", False, -INNER_Y, INNER_Y, -WALL_HALF_X, -INNER_X, [LEFT_WIN]),
        ("right", False, -INNER_Y, INNER_Y, INNER_X, WALL_HALF_X, [RIGHT_DOOR]),
    ]
    for wname, along_x, u0, u1, t0, t1, openings in wall_defs:
        boxes = _wall_boxes_around_openings(u0, u1, PLINTH_Z0, WALL_TOP_Z, openings)
        for idx, (a, b, za, zb) in enumerate(boxes):
            if zb <= FLOOR_Z + 0.5:
                # under a doorway only the stone threshold slab (SUBGRADE_TOP_Z..FLOOR_Z) is built;
                # a solid box down to the sunk skirt would be air below it
                za = SUBGRADE_TOP_Z
            if along_x:
                col_box_bounds(f"wall_{wname}_{idx}", a, b, t0, t1, za, zb, "rubble")
            else:
                col_box_bounds(f"wall_{wname}_{idx}", t0, t1, a, b, za, zb, "rubble")

    # 4. Triangular attic roof collision prism (`col_roof_attic`, 6 unique vertices, matches exact 42-deg slopes)
    base_z = CEILING_Z0
    y_base = EAVE_HALF_Y - max(0.0, base_z - EAVE_Z) / max(1e-3, TAN_P)
    attic_pts = [
        (-EAVE_HALF_X, -y_base, base_z),
        (-EAVE_HALF_X, y_base, base_z),
        (-EAVE_HALF_X, 0.0, RIDGE_Z),
        (EAVE_HALF_X, -y_base, base_z),
        (EAVE_HALF_X, y_base, base_z),
        (EAVE_HALF_X, 0.0, RIDGE_Z),
    ]
    prop_lib.add_col_hull("attic", attic_pts, surface="roof")

    # 4b. Interior partition around its doorway + hearth / chimney breast cover
    hole = [(PART_DOOR[0], PART_DOOR[1], FLOOR_Z, FLOOR_Z + 112.0)]
    for idx, (a, b, za, zb) in enumerate(
        _wall_boxes_around_openings(-INNER_Y, INNER_Y, FLOOR_Z, CEILING_Z0, hole)
    ):
        col_box_bounds(f"part_mid_{idx}", PART_X0, PART_X1, a, b, za, zb, "")
    hx0, hx1, hy0, hy1, hz0, hz1 = HEARTH
    col_box_bounds("hearth", hx0 - 4.0, hx1 + 4.0, hy0 - 4.0, hy1, hz0, hz1 + 5.0, "rubble")
    bx0, bx1, by0, by1, bz0, bz1 = BREAST
    col_box_bounds("chimney_breast", bx0, bx1, by0, by1, bz0 + 5.0, bz1, "rubble")

    # 5. Solid stone chimney hull rising above roof slope
    z_roof_chim = ROOF_WALL_Z + (WALL_HALF_Y - abs(CHIM_Y)) * TAN_P
    col_box_bounds(
        "chimney",
        CHIM_X - CHIM_HALF - 2.0, CHIM_X + CHIM_HALF + 2.0,
        CHIM_Y - CHIM_HALF - 2.0, CHIM_Y + CHIM_HALF + 2.0,
        z_roof_chim - 12.0, CHIM_TOP_Z,
        "rubble",
    )


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest)

    acc_wall = MaterialMeshAccumulator("cottage_wall_plaster", mats["wall"])
    acc_stone = MaterialMeshAccumulator("cottage_stone_trim", mats["stone"])
    acc_roof = MaterialMeshAccumulator("cottage_roof_tiles", mats["roof"])
    acc_timber = MaterialMeshAccumulator("cottage_timber_dark", mats["timber"])
    acc_planks = MaterialMeshAccumulator("cottage_wood_planks", mats["planks"])

    # 1. Sunk stone plinth skirt & water-table cap
    _add_plinth_band(acc_stone, lod1=False)

    # 2. Rubble stone perimeter walls decomposed around widened masonry cutouts
    # Doors cut down to SUBGRADE_TOP_Z (filled by stone threshold) and up by +2u (recessed behind lintel)
    front_cutouts = [
        (FRONT_DOOR[0] - 5.0, FRONT_DOOR[1] + 5.0, SUBGRADE_TOP_Z, FRONT_DOOR[3] + 2.0),
        (FRONT_WIN[0] - 4.0, FRONT_WIN[1] + 4.0, FRONT_WIN[2] - 4.0, FRONT_WIN[3] + 2.0),
    ]
    rear_cutouts = [
        (REAR_WIN[0] - 4.0, REAR_WIN[1] + 4.0, REAR_WIN[2] - 4.0, REAR_WIN[3] + 2.0),
    ]
    left_cutouts = [
        (LEFT_WIN[0] - 4.0, LEFT_WIN[1] + 4.0, LEFT_WIN[2] - 4.0, LEFT_WIN[3] + 2.0),
    ]
    right_cutouts = [
        (RIGHT_DOOR[0] - 5.0, RIGHT_DOOR[1] + 5.0, SUBGRADE_TOP_Z, RIGHT_DOOR[3] + 2.0),
    ]

    wall_specs = [
        (True, -WALL_HALF_X, WALL_HALF_X, -WALL_HALF_Y, -INNER_Y, front_cutouts),
        (True, -WALL_HALF_X, WALL_HALF_X, INNER_Y, WALL_HALF_Y, rear_cutouts),
        (False, -INNER_Y, INNER_Y, -WALL_HALF_X, -INNER_X, left_cutouts),
        (False, -INNER_Y, INNER_Y, INNER_X, WALL_HALF_X, right_cutouts),
    ]
    for along_x, u0, u1, t0, t1, cutouts in wall_specs:
        for a, b, za, zb in _wall_boxes_around_openings(u0, u1, SUBGRADE_TOP_Z, WALL_TOP_Z, cutouts):
            _add_wall_piece(acc_wall, along_x, a, b, t0, t1, za, zb, units_u=128.0, units_v=128.0)

    # 3. Alternating dressed stone corner quoins on all 4 corners
    _add_corner_quoins(acc_stone)

    # 4. Heavy timber doorways & stone doorsteps
    _add_door_trim(
        acc_timber, acc_stone,
        along_x=True,
        u_a=FRONT_DOOR[0], u_b=FRONT_DOOR[1],
        z_bot=FRONT_DOOR[2], z_top=FRONT_DOOR[3],
        t_out=-WALL_HALF_Y, t_in=-INNER_Y,
        out_sign=-1.0,
    )
    _add_door_trim(
        acc_timber, acc_stone,
        along_x=False,
        u_a=RIGHT_DOOR[0], u_b=RIGHT_DOOR[1],
        z_bot=RIGHT_DOOR[2], z_top=RIGHT_DOOR[3],
        t_out=WALL_HALF_X, t_in=INNER_X,
        out_sign=1.0,
    )

    # 5. Shuttered windows with timber frames, heavy lintels, stone sills & slim cross-mullions
    _add_window_trim_and_shutters(
        acc_timber, acc_stone, acc_planks,
        along_x=True,
        u_a=FRONT_WIN[0], u_b=FRONT_WIN[1],
        z_bot=FRONT_WIN[2], z_top=FRONT_WIN[3],
        t_out=-WALL_HALF_Y, t_in=-INNER_Y,
        out_sign=-1.0,
    )
    _add_window_trim_and_shutters(
        acc_timber, acc_stone, acc_planks,
        along_x=True,
        u_a=REAR_WIN[0], u_b=REAR_WIN[1],
        z_bot=REAR_WIN[2], z_top=REAR_WIN[3],
        t_out=WALL_HALF_Y, t_in=INNER_Y,
        out_sign=1.0,
    )
    _add_window_trim_and_shutters(
        acc_timber, acc_stone, acc_planks,
        along_x=False,
        u_a=LEFT_WIN[0], u_b=LEFT_WIN[1],
        z_bot=LEFT_WIN[2], z_top=LEFT_WIN[3],
        t_out=-WALL_HALF_X, t_in=-INNER_X,
        out_sign=-1.0,
    )

    # 6. Gable triangles + timber gable truss framing (-X and +X)
    _add_gable_triangles_and_framing(acc_wall, acc_timber, lod1=False)

    # 7. Steep 42-deg pitched shingle roof, bargeboards, ridge beam, exposed rafter tails & soffits
    _add_roof_and_eaves(acc_roof, acc_timber, acc_planks, lod1=False)

    # 8. Corbeled dark stone chimney at (-120, 40)
    _add_chimney(acc_stone, lod1=False)

    # 9. Enterable interior plank floor, plank ceiling & exposed timber ceiling beams
    _add_interior_structure(acc_planks, acc_timber)
    _add_interior_partition(acc_wall, acc_timber, acc_stone)

    # Finalize exactly 5 render mesh objects (one per VFS material)
    for acc in (acc_wall, acc_stone, acc_roof, acc_timber, acc_planks):
        acc.finalize()

    # 10. Clean non-overlapping convex col_* collision pieces
    _add_collision_hulls()


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    """Closed low-poly exterior shell + pitched roof + chimney (~20-30% tris, ZERO col_* nodes)."""
    prop_lib.reset_scene()
    mats = make_materials(preview_manifest, lod1=True)

    acc_wall = MaterialMeshAccumulator("cottage_lod1_wall", mats["wall"])
    acc_stone = MaterialMeshAccumulator("cottage_lod1_stone", mats["stone"])
    acc_roof = MaterialMeshAccumulator("cottage_lod1_roof", mats["roof"])
    acc_timber = MaterialMeshAccumulator("cottage_lod1_timber", mats["timber"])
    acc_planks = MaterialMeshAccumulator("cottage_lod1_planks", mats["planks"])

    # Closed exterior stone shell resting cleanly on SUBGRADE_TOP_Z (-2.0)
    acc_wall.add_box(
        -WALL_HALF_X, WALL_HALF_X,
        -WALL_HALF_Y, WALL_HALF_Y,
        SUBGRADE_TOP_Z, WALL_TOP_Z,
        units_u=128.0, units_v=128.0,
    )
    # Simplified dark stone base plinth
    _add_plinth_band(acc_stone, lod1=True)

    # Simplified corner stone pilasters (4 tall corner strips stopping cleanly below gable tie-beam!)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            ox = sx * (WALL_HALF_X + 2.5)
            oy = sy * (WALL_HALF_Y + 2.5)
            ix = sx * (WALL_HALF_X - 18.0)
            iy = sy * (WALL_HALF_Y - 18.0)
            acc_stone.add_box(
                min(ox, ix), max(ox, ix),
                min(oy, iy), max(oy, iy),
                PLINTH_CAP_Z, WALL_TOP_Z - 8.5,
                units_u=96.0, units_v=96.0,
            )

    # Simple dark facade door/window lintel & shutter silhouettes strictly proud of outer wall faces
    # Front (-Y) door + window
    acc_timber.add_box(
        FRONT_DOOR[0], FRONT_DOOR[1],
        -WALL_HALF_Y - 1.5, -WALL_HALF_Y,
        FLOOR_Z, FRONT_DOOR[3],
        units_u=96.0, units_v=96.0,
    )
    acc_timber.add_box(
        FRONT_DOOR[0] - 12.0, FRONT_DOOR[1] + 12.0,
        -WALL_HALF_Y - 4.0, -WALL_HALF_Y,
        FRONT_DOOR[3], FRONT_DOOR[3] + 12.0,
        units_u=96.0, units_v=96.0,
    )
    acc_timber.add_box(
        FRONT_WIN[0] - 10.0, FRONT_WIN[1] + 10.0,
        -WALL_HALF_Y - 3.5, -WALL_HALF_Y,
        FRONT_WIN[3], FRONT_WIN[3] + 11.0,
        units_u=96.0, units_v=96.0,
    )
    acc_planks.add_box(
        FRONT_WIN[0] - 32.0, FRONT_WIN[1] + 32.0,
        -WALL_HALF_Y - 2.0, -WALL_HALF_Y,
        FRONT_WIN[2], FRONT_WIN[3],
        units_u=256.0, units_v=128.0,
    )
    # Rear (+Y) window lintel + shutters
    acc_timber.add_box(
        REAR_WIN[0] - 10.0, REAR_WIN[1] + 10.0,
        WALL_HALF_Y, WALL_HALF_Y + 3.5,
        REAR_WIN[3], REAR_WIN[3] + 11.0,
        units_u=96.0, units_v=96.0,
    )
    acc_planks.add_box(
        REAR_WIN[0] - 30.0, REAR_WIN[1] + 30.0,
        WALL_HALF_Y, WALL_HALF_Y + 2.0,
        REAR_WIN[2], REAR_WIN[3],
        units_u=256.0, units_v=128.0,
    )
    # Left (-X) window lintel + shutters
    acc_timber.add_box(
        -WALL_HALF_X - 3.5, -WALL_HALF_X,
        LEFT_WIN[0] - 10.0, LEFT_WIN[1] + 10.0,
        LEFT_WIN[3], LEFT_WIN[3] + 11.0,
        units_u=96.0, units_v=96.0,
    )
    acc_planks.add_box(
        -WALL_HALF_X - 2.0, -WALL_HALF_X,
        LEFT_WIN[0] - 30.0, LEFT_WIN[1] + 30.0,
        LEFT_WIN[2], LEFT_WIN[3],
        units_u=256.0, units_v=128.0,
    )
    # Side (+X) door dark recess + lintel + doorstep
    acc_timber.add_box(
        WALL_HALF_X, WALL_HALF_X + 1.5,
        RIGHT_DOOR[0], RIGHT_DOOR[1],
        FLOOR_Z, RIGHT_DOOR[3],
        units_u=96.0, units_v=96.0,
    )
    acc_timber.add_box(
        WALL_HALF_X, WALL_HALF_X + 4.0,
        RIGHT_DOOR[0] - 12.0, RIGHT_DOOR[1] + 12.0,
        RIGHT_DOOR[3], RIGHT_DOOR[3] + 12.0,
        units_u=96.0, units_v=96.0,
    )
    # Simplified front & side stone doorsteps (cleanly split around SUBGRADE_TOP_Z and plinth_proud)
    acc_stone.add_box(
        FRONT_DOOR[0] - 5.5, FRONT_DOOR[1] + 5.5,
        -WALL_HALF_Y - 14.0, -WALL_HALF_Y,
        SUBGRADE_TOP_Z, FLOOR_Z,
        units_u=96.0, units_v=96.0,
    )
    acc_stone.add_box(
        FRONT_DOOR[0] - 5.5, FRONT_DOOR[1] + 5.5,
        -WALL_HALF_Y - 14.0, -(WALL_HALF_Y + 3.5),
        PLINTH_Z0, SUBGRADE_TOP_Z,
        units_u=96.0, units_v=96.0,
    )
    acc_stone.add_box(
        WALL_HALF_X, WALL_HALF_X + 14.0,
        RIGHT_DOOR[0] - 5.5, RIGHT_DOOR[1] + 5.5,
        SUBGRADE_TOP_Z, FLOOR_Z,
        units_u=96.0, units_v=96.0,
    )
    acc_stone.add_box(
        WALL_HALF_X + 3.5, WALL_HALF_X + 14.0,
        RIGHT_DOOR[0] - 5.5, RIGHT_DOOR[1] + 5.5,
        PLINTH_Z0, SUBGRADE_TOP_Z,
        units_u=96.0, units_v=96.0,
    )

    # Gable triangles + tie beams
    _add_gable_triangles_and_framing(acc_wall, acc_timber, lod1=True)

    # Pitched shingle roof + ridge cap
    _add_roof_and_eaves(acc_roof, acc_timber, acc_planks, lod1=True)

    # Simplified chimney
    _add_chimney(acc_stone, lod1=True)

    for acc in (acc_wall, acc_stone, acc_roof, acc_timber, acc_planks):
        acc.finalize()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0
    build_lod0(preview_manifest)

    # Render 2x2 verification sheet while preview textures are attached
    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )

    # Export LOD0 (automatically strips preview-only stock/HD images before export)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build & export LOD1 (zero collision nodes)
    build_lod1(preview_manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
