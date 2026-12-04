#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: bunker.

Reinforced WWII German concrete pillbox bunker (Regelbau Atlantic Wall style)
in id Tech 3 Z-up coordinates (32 units = 1 m, ground at Z = 0, forward axis -Y,
concrete plinth sunk to Z = -24u so sloped hilltop terrain never gaps).

Footprint & openings match `crates/etgold-modkit/src/showcase/props.rs` exactly:
- Main bunker body: X = -192..+192 (384u), Y = -160..+160 (320u), wall thickness 40u
- Interior cavity:  X = -152..+152 (304u), Y = -120..+120 (240u), floor Z = 4, ceiling Z = 112
- Overhanging roof: X = -208..+208 (416u), Y = -176..+176 (352u), Z = 112..128 (bevelled)
- Front (-Y) twin firing slits: x = -150..-30 and x = +30..+150 (120w), Z = 56..84
- Side (+/-X) firing slits:     y = -48..+48 (96w), Z = 56..84
- Rear (+Y) entrance doorway:   x = -140..-60 (80w), Z = 4..104 (100u clear height)
- Rear L-shaped blast wall:
    * Back shield:      X = -192..-8,   Y = 232..264, Z = -24..112
    * West return wing: X = -192..-160, Y = 160..232, Z = -24..112
    * Walk-in corridor open on the +X side.

Usage:
    blender --background --python maps/iron_valley/props/bunker/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/bunker/textures.json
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
HALF_X = 192.0          # X: -192..+192 (384u main body)
HALF_Y = 160.0          # Y: -160..+160 (320u main body)
WALL_T = 40.0           # 40u reinforced concrete walls
INNER_X = HALF_X - WALL_T  # 152.0
INNER_Y = HALF_Y - WALL_T  # 120.0

OVERHANG = 16.0
ROOF_X = HALF_X + OVERHANG  # 208.0 -> 416u total X
ROOF_Y = HALF_Y + OVERHANG  # 176.0

SINK_Z = -24.0          # Sunk plinth underside
FLOOR_Z = 4.0           # Interior & blast vestibule floor level (raised 4u above Z=0 terrain)
SLIT_Z0 = 56.0          # Firing slit bottom sill
SLIT_Z1 = 84.0          # Firing slit top lintel (28u clear height)
DOOR_Z1 = 104.0         # Rear doorway clear height (100u clear above FLOOR_Z)
WALL_TOP_Z = 112.0      # Wall & blast wall top / interior ceiling
ROOF_TOP_Z = 128.0      # Bevelled overhanging roof slab top
RAMP_LEN = 12.0         # Concrete threshold ramp at open +X vestibule entrance (-8..+4)

# Dark exterior plinth course (6u proud skirt) visible up to Z = 12, capped by a lighter ledge
PLINTH_BAND_Z = 12.0
PLINTH_CAP_Z = 15.5

# Interior partition: front firing room (Y = -120..48) | rear ammo/rest room (Y = 60..120)
PART_Y0 = 48.0
PART_Y1 = 60.0
PART_DOOR_X = (24.0, 104.0)   # 80u wide, offset from the rear entrance (no straight sightline)
FIRE_STEP_Z = 12.0            # 8u firing step under every slit (eye ~76u above floor, inside 56..84)

CORNER_CH = 20.0        # 45-deg vertical chamfer on outer bunker corners
ROOF_CH = 26.0          # 45-deg chamfer on overhanging roof slab corners

# Openings (exact props.rs centers & widths)
FRONT_SLITS = ((-150.0, -30.0), (30.0, 150.0))  # 120u wide each
SIDE_SLIT = (-48.0, 48.0)                        # 96u wide
DOOR_X = (-140.0, -60.0)                         # 80u wide at x = -100

# L-shaped blast wall behind rear doorway
BLAST_X0 = -192.0
BLAST_X1 = -8.0
BLAST_WING_X1 = -160.0
BLAST_Y0 = 160.0
BLAST_SHIELD_Y0 = 232.0
BLAST_Y1 = 264.0        # Total Y: -176..+264 = 440u
BLAST_CH = 12.0         # Outer corner chamfer at (-192, +264)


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

    def _merge_temp(
        self,
        tmp: bmesh.BMesh,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        rot90: bool = False,
    ) -> None:
        bmesh.ops.recalc_face_normals(tmp, faces=tmp.faces)
        vert_map: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
        for v in tmp.verts:
            vert_map[v] = self.bm.verts.new(v.co)
        new_faces: list[bmesh.types.BMFace] = []
        for f in tmp.faces:
            try:
                nf = self.bm.faces.new([vert_map[v] for v in f.verts])
                new_faces.append(nf)
            except ValueError:
                pass
        tmp.free()
        self._apply_uv_to_faces(
            new_faces,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            rot90=rot90,
        )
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
        """Box whose every face maps the whole texture once (crates, lockers, panels)."""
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
        faces = self._merge_temp(tmp)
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

    def add_poly_extrude(
        self,
        poly_xy: Sequence[tuple[float, float]],
        z0: float,
        z1: float,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
    ) -> None:
        """Extrude a CCW 2D polygon vertically from z0 to z1 as a clean closed prism."""
        n = len(poly_xy)
        if n < 3 or abs(z1 - z0) < 1e-4:
            return
        tmp = bmesh.new()
        bot = [tmp.verts.new((float(x), float(y), float(z0))) for x, y in poly_xy]
        top = [tmp.verts.new((float(x), float(y), float(z1))) for x, y in poly_xy]
        tmp.faces.new(list(reversed(bot)))
        tmp.faces.new(top)
        for i in range(n):
            j = (i + 1) % n
            tmp.faces.new([bot[i], bot[j], top[j], top[i]])
        self._merge_temp(tmp, units_per_tile=units_per_tile, uv_offset=uv_offset)

    def add_frustum_poly(
        self,
        bot_xy: Sequence[tuple[float, float]],
        top_xy: Sequence[tuple[float, float]],
        z0: float,
        z1: float,
        *,
        cap_bottom: bool = True,
        cap_top: bool = True,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
    ) -> None:
        """Create a closed lofted prism between matching-count CCW 2D polygons at z0 and z1."""
        n = len(bot_xy)
        assert n == len(top_xy) and n >= 3
        tmp = bmesh.new()
        bot = [tmp.verts.new((float(x), float(y), float(z0))) for x, y in bot_xy]
        top = [tmp.verts.new((float(x), float(y), float(z1))) for x, y in top_xy]
        if cap_bottom:
            tmp.faces.new(list(reversed(bot)))
        if cap_top:
            tmp.faces.new(top)
        for i in range(n):
            j = (i + 1) % n
            tmp.faces.new([bot[i], bot[j], top[j], top[i]])
        self._merge_temp(tmp, units_per_tile=units_per_tile, uv_offset=uv_offset)

    def add_cylinder(
        self,
        center: Sequence[float],
        radius_bot: float,
        radius_top: float,
        height: float,
        *,
        segments: int = 12,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        units_per_tile: float = 64.0,
    ) -> None:
        tmp = bmesh.new()
        bmesh.ops.create_cone(
            tmp,
            cap_ends=True,
            cap_tris=False,
            segments=int(segments),
            radius1=float(radius_bot),
            radius2=float(radius_top),
            depth=float(height),
        )
        rot_m = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_m = Matrix.Translation(Vector(center))
        bmesh.ops.transform(tmp, matrix=trans_m @ rot_m, verts=tmp.verts)
        self._merge_temp(tmp, units_per_tile=units_per_tile)

    def add_corbel_y(
        self,
        x0: float,
        x1: float,
        y_wall: float,
        y_tip: float,
        z_bot: float,
        z_top: float,
        *,
        units_per_tile: float = 128.0,
    ) -> None:
        """Triangular concrete bracket in the Y-Z plane extruded along X."""
        tmp = bmesh.new()
        v0 = tmp.verts.new((x0, y_wall, z_bot))
        v1 = tmp.verts.new((x0, y_wall, z_top))
        v2 = tmp.verts.new((x0, y_tip, z_top))
        v3 = tmp.verts.new((x1, y_wall, z_bot))
        v4 = tmp.verts.new((x1, y_wall, z_top))
        v5 = tmp.verts.new((x1, y_tip, z_top))
        tmp.faces.new([v0, v1, v2])
        tmp.faces.new([v3, v5, v4])
        tmp.faces.new([v0, v3, v4, v1])
        tmp.faces.new([v1, v4, v5, v2])
        tmp.faces.new([v0, v2, v5, v3])
        self._merge_temp(tmp, units_per_tile=units_per_tile)

    def add_ramp_x(
        self,
        x_high: float,
        x_low: float,
        y0: float,
        y1: float,
        z_bot: float,
        z_high: float,
        z_low: float,
        *,
        units_per_tile: float = 96.0,
    ) -> None:
        """Closed 6-face concrete ramp prism sloping along X from (x_high, z_high) to (x_low, z_low)."""
        xa, xb = min(x_high, x_low), max(x_high, x_low)
        za = z_high if x_high < x_low else z_low
        zb = z_low if x_high < x_low else z_high
        tmp = bmesh.new()
        v = [
            tmp.verts.new((xa, y0, z_bot)),
            tmp.verts.new((xb, y0, z_bot)),
            tmp.verts.new((xb, y1, z_bot)),
            tmp.verts.new((xa, y1, z_bot)),
            tmp.verts.new((xa, y0, za)),
            tmp.verts.new((xb, y0, zb)),
            tmp.verts.new((xb, y1, zb)),
            tmp.verts.new((xa, y1, za)),
        ]
        tmp.faces.new([v[0], v[3], v[2], v[1]])  # bottom
        tmp.faces.new([v[4], v[5], v[6], v[7]])  # sloped top
        tmp.faces.new([v[0], v[1], v[5], v[4]])  # -Y
        tmp.faces.new([v[2], v[3], v[7], v[6]])  # +Y
        tmp.faces.new([v[0], v[4], v[7], v[3]])  # -X
        tmp.faces.new([v[1], v[2], v[6], v[5]])  # +X
        self._merge_temp(tmp, units_per_tile=units_per_tile)

    def build_object(self) -> bpy.types.Object | None:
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


def chamfered_rect(
    x0: float,
    x1: float,
    y0: float,
    y1: float,
    ch_fw: float,
    ch_fe: float,
    ch_re: float,
    ch_rw: float,
) -> list[tuple[float, float]]:
    """Return a CCW 8-point chamfered rectangle (collapsing zero-chamfer corners cleanly)."""
    pts: list[tuple[float, float]] = []
    # Front-West (-X, -Y)
    if ch_fw > 1e-4:
        pts.append((x0, y0 + ch_fw))
        pts.append((x0 + ch_fw, y0))
    else:
        pts.append((x0, y0))
    # Front-East (+X, -Y)
    if ch_fe > 1e-4:
        pts.append((x1 - ch_fe, y0))
        pts.append((x1, y0 + ch_fe))
    else:
        pts.append((x1, y0))
    # Rear-East (+X, +Y)
    if ch_re > 1e-4:
        pts.append((x1, y1 - ch_re))
        pts.append((x1 - ch_re, y1))
    else:
        pts.append((x1, y1))
    # Rear-West (-X, +Y)
    if ch_rw > 1e-4:
        pts.append((x0 + ch_rw, y1))
        pts.append((x0, y1 - ch_rw))
    else:
        pts.append((x0, y1))
    return pts


def add_wall_layer_x(
    acc: MaterialMeshAccumulator,
    x0: float,
    x1: float,
    y0: float,
    y1: float,
    z0: float,
    z1: float,
    openings: Sequence[tuple[float, float, float, float]],
    *,
    units_per_tile: float = 128.0,
) -> None:
    """Build a wall running along X (x0..x1, thickness y0..y1) cleanly split around rectangular openings."""
    ordered = sorted(openings, key=lambda o: o[0])
    cursor = x0
    for ox0, ox1, oz0, oz1 in ordered:
        if ox0 > cursor + 1e-3:
            acc.add_box(cursor, ox0, y0, y1, z0, z1, units_per_tile=units_per_tile)
        if oz0 > z0 + 1e-3:
            acc.add_box(ox0, ox1, y0, y1, z0, oz0, units_per_tile=units_per_tile)
        if z1 > oz1 + 1e-3:
            acc.add_box(ox0, ox1, y0, y1, oz1, z1, units_per_tile=units_per_tile)
        cursor = max(cursor, ox1)
    if x1 > cursor + 1e-3:
        acc.add_box(cursor, x1, y0, y1, z0, z1, units_per_tile=units_per_tile)


def add_wall_layer_y(
    acc: MaterialMeshAccumulator,
    x0: float,
    x1: float,
    y0: float,
    y1: float,
    z0: float,
    z1: float,
    openings: Sequence[tuple[float, float, float, float]],
    *,
    units_per_tile: float = 128.0,
) -> None:
    """Build a wall running along Y (y0..y1, thickness x0..x1) cleanly split around rectangular openings."""
    ordered = sorted(openings, key=lambda o: o[0])
    cursor = y0
    for oy0, oy1, oz0, oz1 in ordered:
        if oy0 > cursor + 1e-3:
            acc.add_box(x0, x1, cursor, oy0, z0, z1, units_per_tile=units_per_tile)
        if oz0 > z0 + 1e-3:
            acc.add_box(x0, x1, oy0, oy1, z0, oz0, units_per_tile=units_per_tile)
        if z1 > oz1 + 1e-3:
            acc.add_box(x0, x1, oy0, oy1, oz1, z1, units_per_tile=units_per_tile)
        cursor = max(cursor, oy1)
    if y1 > cursor + 1e-3:
        acc.add_box(x0, x1, cursor, y1, z0, z1, units_per_tile=units_per_tile)


def add_embrasure_trim_x(
    trim: MaterialMeshAccumulator,
    sx0: float,
    sx1: float,
    sz0: float,
    sz1: float,
    y_outer: float,
    y_inner: float,
    outward_sign: float,
) -> None:
    """Build crisp 3-step anti-ricochet concrete embrasure linings + proud outer frame on a Y-facing wall."""
    # Wall depth slices matching the wall layers:
    # Step 0 (outermost 12u): widened by +10u in X and +10u in Z
    # Step 1 (middle 12u):    widened by +5u in X and +5u in Z
    # Step 2 (throat 16u):    exact slit dimensions (sx0..sx1, sz0..sz1)
    d = outward_sign
    y_s0_a = y_outer
    y_s0_b = y_outer - d * 12.0
    y_s1_b = y_outer - d * 24.0
    y_s2_b = y_inner

    lin = 2.0  # concrete lining thickness inside each step reveal
    steps = [
        (min(y_s0_a, y_s0_b), max(y_s0_a, y_s0_b), 10.0),
        (min(y_s0_b, y_s1_b), max(y_s0_b, y_s1_b), 5.0),
        (min(y_s1_b, y_s2_b), max(y_s1_b, y_s2_b), 0.0),
    ]
    for ya, yb, pad in steps:
        ax0, ax1 = sx0 - pad, sx1 + pad
        az0, az1 = sz0 - pad, sz1 + pad
        # Bottom sill & top lintel concrete liners
        trim.add_box(ax0, ax1, ya, yb, az0, az0 + lin, units_per_tile=96.0)
        trim.add_box(ax0, ax1, ya, yb, az1 - lin, az1, units_per_tile=96.0)
        # Left & right vertical cheek liners
        trim.add_box(ax0, ax0 + lin, ya, yb, az0 + lin, az1 - lin, units_per_tile=96.0)
        trim.add_box(ax1 - lin, ax1, ya, yb, az0 + lin, az1 - lin, units_per_tile=96.0)

    # Outer proud surround frame (4.5u wide border, 2.5u proud of wall face)
    fy0 = min(y_outer, y_outer + d * 2.5)
    fy1 = max(y_outer, y_outer + d * 2.5)
    ox0, ox1 = sx0 - 10.0, sx1 + 10.0
    oz0, oz1 = sz0 - 10.0, sz1 + 10.0
    bw = 4.5
    trim.add_box(ox0 - bw, ox1 + bw, fy0, fy1, oz0 - bw, oz0 + lin, units_per_tile=96.0)
    trim.add_box(ox0 - bw, ox1 + bw, fy0, fy1, oz1 - lin, oz1 + bw, units_per_tile=96.0)
    trim.add_box(ox0 - bw, ox0 + lin, fy0, fy1, oz0 + lin, oz1 - lin, units_per_tile=96.0)
    trim.add_box(ox1 - lin, ox1 + bw, fy0, fy1, oz0 + lin, oz1 - lin, units_per_tile=96.0)


def add_embrasure_trim_y(
    trim: MaterialMeshAccumulator,
    sy0: float,
    sy1: float,
    sz0: float,
    sz1: float,
    x_outer: float,
    x_inner: float,
    outward_sign: float,
) -> None:
    """Build crisp 3-step anti-ricochet concrete embrasure linings + proud outer frame on an X-facing wall."""
    d = outward_sign
    x_s0_a = x_outer
    x_s0_b = x_outer - d * 12.0
    x_s1_b = x_outer - d * 24.0
    x_s2_b = x_inner

    lin = 2.0
    steps = [
        (min(x_s0_a, x_s0_b), max(x_s0_a, x_s0_b), 10.0),
        (min(x_s0_b, x_s1_b), max(x_s0_b, x_s1_b), 5.0),
        (min(x_s1_b, x_s2_b), max(x_s1_b, x_s2_b), 0.0),
    ]
    for xa, xb, pad in steps:
        ay0, ay1 = sy0 - pad, sy1 + pad
        az0, az1 = sz0 - pad, sz1 + pad
        trim.add_box(xa, xb, ay0, ay1, az0, az0 + lin, units_per_tile=96.0)
        trim.add_box(xa, xb, ay0, ay1, az1 - lin, az1, units_per_tile=96.0)
        trim.add_box(xa, xb, ay0, ay0 + lin, az0 + lin, az1 - lin, units_per_tile=96.0)
        trim.add_box(xa, xb, ay1 - lin, ay1, az0 + lin, az1 - lin, units_per_tile=96.0)

    fx0 = min(x_outer, x_outer + d * 2.5)
    fx1 = max(x_outer, x_outer + d * 2.5)
    oy0, oy1 = sy0 - 10.0, sy1 + 10.0
    oz0, oz1 = sz0 - 10.0, sz1 + 10.0
    bw = 4.5
    trim.add_box(fx0, fx1, oy0 - bw, oy1 + bw, oz0 - bw, oz0 + lin, units_per_tile=96.0)
    trim.add_box(fx0, fx1, oy0 - bw, oy1 + bw, oz1 - lin, oz1 + bw, units_per_tile=96.0)
    trim.add_box(fx0, fx1, oy0 - bw, oy0 + lin, oz0 + lin, oz1 - lin, units_per_tile=96.0)
    trim.add_box(fx0, fx1, oy1 - lin, oy1 + bw, oz0 + lin, oz1 - lin, units_per_tile=96.0)


def add_form_tie_dimple(
    trim: MaterialMeshAccumulator,
    metal: MaterialMeshAccumulator,
    pos: tuple[float, float, float],
    normal_axis: str,
) -> None:
    """Add an authentic WWII concrete formwork tie-rod dimple plug (clean low-poly)."""
    x, y, z = pos
    r_plug = 1.8
    if normal_axis == "-Y":
        metal.add_box(x - r_plug, x + r_plug, y - 0.9, y + 0.1, z - r_plug, z + r_plug, units_per_tile=32.0)
    elif normal_axis == "+Y":
        metal.add_box(x - r_plug, x + r_plug, y - 0.1, y + 0.9, z - r_plug, z + r_plug, units_per_tile=32.0)
    elif normal_axis == "-X":
        metal.add_box(x - 0.9, x + 0.1, y - r_plug, y + r_plug, z - r_plug, z + r_plug, units_per_tile=32.0)
    elif normal_axis == "+X":
        metal.add_box(x - 0.1, x + 0.9, y - r_plug, y + r_plug, z - r_plug, z + r_plug, units_per_tile=32.0)


def make_materials(preview_manifest: dict[str, dict]) -> dict[str, bpy.types.Material]:
    return {
        # Light weathered board-formed concrete body (W:ET Battery/Seawall look) ...
        "wall": prop_lib.make_vfs_material(
            "textures/seawall_wall/wall03_mid",
            fallback_srgb=(0.3334, 0.3221, 0.2959),
            roughness=0.90,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        # ... framed by darker, rain-stained plinth and roof-fascia bands.
        "band": prop_lib.make_vfs_material(
            "textures/miltary_wall/concrete_m01",
            fallback_srgb=(0.1887, 0.1935, 0.2058),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "crate": prop_lib.make_vfs_material(
            "textures/props/box_c02",
            fallback_srgb=(0.157, 0.1524, 0.1154),
            roughness=0.86,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "locker": prop_lib.make_vfs_material(
            "textures/props/lockers_c01",
            fallback_srgb=(0.1596, 0.1565, 0.1344),
            roughness=0.6,
            metallic=0.5,
            preview_manifest=preview_manifest,
        ),
        "panel": prop_lib.make_vfs_material(
            "textures/props/controlpanel_c06",
            fallback_srgb=(0.179, 0.1728, 0.1366),
            roughness=0.6,
            metallic=0.4,
            preview_manifest=preview_manifest,
        ),
        "trim": prop_lib.make_vfs_material(
            "textures/miltary_wall/concrete_c05",
            fallback_srgb=(0.2537, 0.2587, 0.2487),
            roughness=0.88,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "floor": prop_lib.make_vfs_material(
            "textures/town_floor/floor_d01",
            fallback_srgb=(0.2012, 0.2014, 0.1947),
            roughness=0.92,
            metallic=0.0,
            preview_manifest=preview_manifest,
        ),
        "metal": prop_lib.make_vfs_material(
            "textures/metals_sd/detail_b",
            fallback_srgb=(0.1316, 0.1345, 0.1054),
            roughness=0.52,
            metallic=0.78,
            preview_manifest=preview_manifest,
        ),
    }


def build_roof_assembly(
    wall: MaterialMeshAccumulator,
    trim: MaterialMeshAccumulator,
    metal: MaterialMeshAccumulator,
    *,
    band: MaterialMeshAccumulator,
    lod1: bool = False,
) -> None:
    """Build the heavy overhanging bevelled concrete roof slab, soffit corbel, scuppers, and vent cowl."""
    # 1. Stepped lower concrete soffit/corbel ring (Z = 107..112) wrapping wall perimeter
    if not lod1:
        corbel_bot = chamfered_rect(
            -HALF_X - 5.0, HALF_X + 5.0, -HALF_Y - 5.0, HALF_Y + 5.0,
            CORNER_CH + 1.0, CORNER_CH + 1.0, CORNER_CH + 1.0, 0.0,
        )
        corbel_top = chamfered_rect(
            -HALF_X - 9.0, HALF_X + 9.0, -HALF_Y - 9.0, HALF_Y + 9.0,
            CORNER_CH + 2.5, CORNER_CH + 2.5, CORNER_CH + 2.5, 0.0,
        )
        # Keep corbel strictly outside interior cavity by using solid skirt bands on the 4 sides
        # (built cleanly as an 8-point frustum at Z=108..112? No: that would block interior Z=108..112!)
        # Instead, place the corbel at Z = 108..112 as exterior drip bands outside +/-192 and +/-160:
        # Front (-Y) corbel strip
        trim.add_box(-HALF_X + CORNER_CH, HALF_X - CORNER_CH, -HALF_Y - 7.0, -HALF_Y, 108.0, WALL_TOP_Z, bevel_width=1.0)
        # Rear (+Y) corbel strip (starts clear of west blast wing coping cap at x = -158.5)
        trim.add_box(BLAST_WING_X1 + 1.5, HALF_X - CORNER_CH, HALF_Y, HALF_Y + 7.0, 108.0, WALL_TOP_Z, bevel_width=1.0)
        # East (+X) corbel strip
        trim.add_box(HALF_X, HALF_X + 7.0, -HALF_Y + CORNER_CH, HALF_Y - CORNER_CH, 108.0, WALL_TOP_Z, bevel_width=1.0)
        # West (-X) corbel strip
        trim.add_box(-HALF_X - 7.0, -HALF_X, -HALF_Y + CORNER_CH, HALF_Y, 108.0, WALL_TOP_Z, bevel_width=1.0)
        del corbel_bot, corbel_top

    # 2. Main overhanging bevelled concrete roof slab (Z = 112..128)
    #    - Vertical fascia: Z = 112..120 at +/-208 x +/-176, 26u corner chamfers
    #    - 45-deg upper bevel: Z = 120..128 tapering inward 9u to +/-199 x +/-167, 23u corner chamfers
    roof_outer = chamfered_rect(-ROOF_X, ROOF_X, -ROOF_Y, ROOF_Y, ROOF_CH, ROOF_CH, ROOF_CH, ROOF_CH)
    roof_top = chamfered_rect(
        -ROOF_X + 9.0, ROOF_X - 9.0, -ROOF_Y + 9.0, ROOF_Y - 9.0,
        ROOF_CH - 3.0, ROOF_CH - 3.0, ROOF_CH - 3.0, ROOF_CH - 3.0,
    )
    # Dark weathered concrete fascia band (rain-stained lintel line under the bevel)
    band.add_poly_extrude(roof_outer, WALL_TOP_Z, 120.0, units_per_tile=128.0)
    wall.add_frustum_poly(
        roof_outer, roof_top, 120.0, ROOF_TOP_Z,
        cap_bottom=False, cap_top=False, units_per_tile=128.0,
    )
    # Lighter poured concrete roof deck cap (Z = 127.0..128.0) cleanly capping the top without coplanar z-fighting
    roof_cap_inner = chamfered_rect(
        -ROOF_X + 10.5, ROOF_X - 10.5, -ROOF_Y + 10.5, ROOF_Y - 10.5,
        ROOF_CH - 3.5, ROOF_CH - 3.5, ROOF_CH - 3.5, ROOF_CH - 3.5,
    )
    trim.add_frustum_poly(
        roof_top, roof_cap_inner, ROOF_TOP_Z - 0.5, ROOF_TOP_Z,
        cap_bottom=True, cap_top=True, units_per_tile=128.0,
    )

    # 3. Roof drainage scuppers (sloped dark iron runoff channels hugging the 45-deg roof bevel)
    def add_sloped_scupper_y(cx: float, y_edge: float, sign_y: float) -> None:
        y_in = y_edge - sign_y * 10.0
        y_out = y_edge + sign_y * 1.6
        hw = 3.2
        tmp = bmesh.new()
        v = [
            tmp.verts.new((cx - hw, y_in, 127.0)),
            tmp.verts.new((cx + hw, y_in, 127.0)),
            tmp.verts.new((cx + hw, y_in, 128.8)),
            tmp.verts.new((cx - hw, y_in, 128.8)),
            tmp.verts.new((cx - hw, y_out, 118.4)),
            tmp.verts.new((cx + hw, y_out, 118.4)),
            tmp.verts.new((cx + hw, y_out, 120.8)),
            tmp.verts.new((cx - hw, y_out, 120.8)),
        ]
        tmp.faces.new([v[0], v[3], v[2], v[1]])
        tmp.faces.new([v[4], v[5], v[6], v[7]])
        tmp.faces.new([v[0], v[1], v[5], v[4]])
        tmp.faces.new([v[2], v[3], v[7], v[6]])
        tmp.faces.new([v[0], v[4], v[7], v[3]])
        tmp.faces.new([v[1], v[2], v[6], v[5]])
        metal._merge_temp(tmp, units_per_tile=48.0)
        if not lod1:
            metal.add_box(
                cx - hw - 0.6, cx + hw + 0.6,
                min(y_edge, y_out + sign_y * 0.6), max(y_edge, y_out + sign_y * 0.6),
                117.6, 120.2, units_per_tile=48.0,
            )

    def add_sloped_scupper_x(x_edge: float, cy: float, sign_x: float) -> None:
        x_in = x_edge - sign_x * 10.0
        x_out = x_edge + sign_x * 1.6
        hw = 3.2
        tmp = bmesh.new()
        v = [
            tmp.verts.new((x_in, cy - hw, 127.0)),
            tmp.verts.new((x_in, cy + hw, 127.0)),
            tmp.verts.new((x_in, cy + hw, 128.8)),
            tmp.verts.new((x_in, cy - hw, 128.8)),
            tmp.verts.new((x_out, cy - hw, 118.4)),
            tmp.verts.new((x_out, cy + hw, 118.4)),
            tmp.verts.new((x_out, cy + hw, 120.8)),
            tmp.verts.new((x_out, cy - hw, 120.8)),
        ]
        tmp.faces.new([v[0], v[3], v[2], v[1]])
        tmp.faces.new([v[4], v[5], v[6], v[7]])
        tmp.faces.new([v[0], v[1], v[5], v[4]])
        tmp.faces.new([v[2], v[3], v[7], v[6]])
        tmp.faces.new([v[0], v[4], v[7], v[3]])
        tmp.faces.new([v[1], v[2], v[6], v[5]])
        metal._merge_temp(tmp, units_per_tile=48.0)
        if not lod1:
            metal.add_box(
                min(x_edge, x_out + sign_x * 0.6), max(x_edge, x_out + sign_x * 0.6),
                cy - hw - 0.6, cy + hw + 0.6,
                117.6, 120.2, units_per_tile=48.0,
            )

    for sx in (-120.0, 0.0, 120.0):
        add_sloped_scupper_y(sx, -ROOF_Y, -1.0)
        add_sloped_scupper_y(sx, ROOF_Y, +1.0)
    for sy in (-72.0, 72.0):
        add_sloped_scupper_x(-ROOF_X, sy, -1.0)
        add_sloped_scupper_x(ROOF_X, sy, +1.0)

    # 4. Armored steel roof mushroom ventilation pipe & cowl (rear-east quadrant, matches reference.png)
    vx, vy = 96.0, 56.0
    segs = 8 if lod1 else 12
    trim.add_cylinder((vx, vy, ROOF_TOP_Z + 1.5), 14.5, 12.0, 3.0, segments=segs, units_per_tile=64.0)
    metal.add_cylinder((vx, vy, ROOF_TOP_Z + 5.5), 7.2, 6.8, 5.4, segments=segs, units_per_tile=48.0)
    metal.add_cylinder((vx, vy, ROOF_TOP_Z + 9.0), 13.8, 11.8, 3.0, segments=segs, units_per_tile=48.0)
    metal.add_cylinder((vx, vy, ROOF_TOP_Z + 11.4), 11.8, 6.0, 2.0, segments=segs, units_per_tile=48.0)


def build_blast_wall(
    wall: MaterialMeshAccumulator,
    trim: MaterialMeshAccumulator,
    floor: MaterialMeshAccumulator,
    metal: MaterialMeshAccumulator,
    *,
    band: MaterialMeshAccumulator,
    lod1: bool = False,
) -> None:
    """Build the L-shaped reinforced concrete blast wall + vestibule floor matching props.rs."""
    # Back shield (X = -192..-8, Y = 232..264, Z = -24..108.5) with chamfered outer corner (-192, +264)
    # and bevelled free end on +X side.
    cap_z0 = WALL_TOP_Z - 3.5 if not lod1 else WALL_TOP_Z
    shield_poly = chamfered_rect(
        BLAST_X0, BLAST_X1, BLAST_SHIELD_Y0, BLAST_Y1,
        0.0, 0.0 if lod1 else 3.0, 0.0 if lod1 else 3.0, BLAST_CH,
    )
    wall.add_poly_extrude(shield_poly, SINK_Z, cap_z0, units_per_tile=128.0)

    # West return wing (X = -192..-160, Y = 160..232, Z = -24..108.5)
    wall.add_box(BLAST_X0, BLAST_WING_X1, BLAST_Y0, BLAST_SHIELD_Y0, SINK_Z, cap_z0, units_per_tile=128.0)

    if not lod1:
        # Concrete coping cap on top of both blast wall segments (Z = 108.5..112.0, slightly proud)
        cap_shield_bot = chamfered_rect(
            BLAST_X0 - 1.5, BLAST_X1 + 1.5, BLAST_SHIELD_Y0 - 1.5, BLAST_Y1 + 1.5,
            0.0, 3.5, 3.5, BLAST_CH + 1.0,
        )
        cap_shield_top = chamfered_rect(
            BLAST_X0 + 0.5, BLAST_X1 - 0.5, BLAST_SHIELD_Y0 + 0.5, BLAST_Y1 - 0.5,
            0.0, 2.5, 2.5, BLAST_CH - 0.5,
        )
        trim.add_frustum_poly(cap_shield_bot, cap_shield_top, cap_z0, WALL_TOP_Z, units_per_tile=96.0)

        trim.add_box(
            BLAST_X0 - 1.5, BLAST_WING_X1 + 1.5, BLAST_Y0, BLAST_SHIELD_Y0 - 1.5,
            cap_z0, WALL_TOP_Z, bevel_width=1.2, units_per_tile=96.0,
        )

        # Exterior plinth skirt strictly OUTSIDE the outer faces of the L-shaped blast wall
        # (zero overlap at Y = 232 or Z = -24 with the blast shield!)
        pl_z_mid = PLINTH_BAND_Z
        pl_z_top = PLINTH_CAP_Z
        # West outer strip (X = -197..-192, Y = 160..252)
        band.add_box(BLAST_X0 - 5.0, BLAST_X0, BLAST_Y0, BLAST_Y1 - BLAST_CH, SINK_Z, pl_z_mid, units_per_tile=128.0)
        trim.add_box(
            BLAST_X0 - 5.0, BLAST_X0, BLAST_Y0, BLAST_Y1 - BLAST_CH,
            pl_z_mid, pl_z_top, bevel_width=1.0, units_per_tile=96.0,
        )
        # Rear-West chamfered corner plinth wedge (strictly outside the 45-deg corner chamfer)
        blast_corner_bot = [
            (BLAST_X0 - 5.0, BLAST_Y1 - BLAST_CH),
            (BLAST_X0, BLAST_Y1 - BLAST_CH),
            (BLAST_X0 + BLAST_CH, BLAST_Y1),
            (BLAST_X0 + BLAST_CH, BLAST_Y1 + 5.0),
        ]
        blast_corner_top = [
            (BLAST_X0 - 3.5, BLAST_Y1 - BLAST_CH),
            (BLAST_X0, BLAST_Y1 - BLAST_CH),
            (BLAST_X0 + BLAST_CH, BLAST_Y1),
            (BLAST_X0 + BLAST_CH, BLAST_Y1 + 3.5),
        ]
        band.add_poly_extrude(blast_corner_bot, SINK_Z, pl_z_mid, units_per_tile=128.0)
        trim.add_frustum_poly(blast_corner_bot, blast_corner_top, pl_z_mid, pl_z_top, units_per_tile=96.0)
        # Rear (+Y) outer strip (X = -180..-11, Y = 264..269)
        band.add_box(BLAST_X0 + BLAST_CH, BLAST_X1 - 3.0, BLAST_Y1, BLAST_Y1 + 5.0, SINK_Z, pl_z_mid, units_per_tile=128.0)
        trim.add_box(
            BLAST_X0 + BLAST_CH, BLAST_X1 - 3.0, BLAST_Y1, BLAST_Y1 + 5.0,
            pl_z_mid, pl_z_top, bevel_width=1.0, units_per_tile=96.0,
        )

        # Form-tie dimples on the blast wall
        for bx in (-152.0, -104.0, -56.0, -24.0):
            for bz in (28.0, 68.0, 96.0):
                add_form_tie_dimple(trim, metal, (bx, BLAST_Y1, bz), "+Y")
                add_form_tie_dimple(trim, metal, (bx, BLAST_SHIELD_Y0, bz), "-Y")
        for by in (180.0, 212.0):
            for bz in (28.0, 68.0, 96.0):
                add_form_tie_dimple(trim, metal, (BLAST_X0, by, bz), "-X")

    # Blast vestibule paved stone floor (Z = -24..FLOOR_Z) + smooth concrete entry ramp on +X (-8..+4)
    floor.add_box(BLAST_WING_X1, BLAST_X1, BLAST_Y0, BLAST_SHIELD_Y0, SINK_Z, FLOOR_Z, units_per_tile=96.0)
    trim.add_ramp_x(
        BLAST_X1, BLAST_X1 + RAMP_LEN,
        BLAST_Y0, BLAST_SHIELD_Y0,
        SINK_Z, FLOOR_Z, 0.5,
        units_per_tile=96.0,
    )


def build_interior_rooms(
    wall: MaterialMeshAccumulator,
    trim: MaterialMeshAccumulator,
    metal: MaterialMeshAccumulator,
    crate: MaterialMeshAccumulator,
    locker: MaterialMeshAccumulator,
    panel: MaterialMeshAccumulator,
) -> None:
    """Firing room / ammo-rest room partition, firing steps under the slits, and cover masses."""
    px0, px1 = PART_DOOR_X
    # Cross partition (Y = 48..60) split around its 80u doorway (Z = 4..104, 100u clear like the
    # rear entrance: the ceiling sits at Z = 112 so a 112u-tall opening cannot fit).
    wall.add_box(-INNER_X, px0, PART_Y0, PART_Y1, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_box(px1, INNER_X, PART_Y0, PART_Y1, FLOOR_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_box(px0, px1, PART_Y0, PART_Y1, DOOR_Z1, WALL_TOP_Z, units_per_tile=128.0)
    # Concrete door surround (both faces) + steel jamb plates
    for y_face, d in ((PART_Y0, -1.0), (PART_Y1, 1.0)):
        ya, yb = sorted((y_face, y_face + d * 2.0))
        trim.add_box(px0 - 6.0, px1 + 6.0, ya, yb, DOOR_Z1, DOOR_Z1 + 6.0, units_per_tile=96.0)
        trim.add_box(px0 - 6.0, px0, ya, yb, FLOOR_Z, DOOR_Z1, units_per_tile=96.0)
        trim.add_box(px1, px1 + 6.0, ya, yb, FLOOR_Z, DOOR_Z1, units_per_tile=96.0)
    metal.add_box(px0, px0 + 1.6, PART_Y0, PART_Y1, FLOOR_Z, DOOR_Z1, units_per_tile=48.0)
    metal.add_box(px1 - 1.6, px1, PART_Y0, PART_Y1, FLOOR_Z, DOOR_Z1, units_per_tile=48.0)
    # Telephone / signal control panel on the firing-room face of the partition
    panel.add_box_unit_uv(-112.0, -56.0, PART_Y0 - 3.0, PART_Y0, 46.0, 96.0)

    # Firing steps under the front and side embrasures
    for sx0, sx1 in FRONT_SLITS:
        trim.add_box(sx0, sx1, -INNER_Y, -INNER_Y + 28.0, FLOOR_Z, FIRE_STEP_Z, bevel_width=1.0, units_per_tile=96.0)
    sy0, sy1 = SIDE_SLIT
    for sgn in (-1.0, 1.0):
        xa, xb = sorted((sgn * INNER_X, sgn * (INNER_X - 24.0)))
        trim.add_box(xa, xb, sy0, sy1, FLOOR_Z, FIRE_STEP_Z, bevel_width=1.0, units_per_tile=96.0)

    # Firing-room ammo crate mass (stack 48u tall + single 24u crate) facing the partition doorway
    for cx0, cx1, levels in ((-44.0, -20.0, 2), (-20.0, 4.0, 1)):
        for lv in range(levels):
            z0 = FLOOR_Z + lv * 24.0
            crate.add_box_unit_uv(cx0 + 0.5, cx1 - 0.5, 8.5, 31.5, z0, z0 + 24.0)
    crate.add_box_unit_uv(-41.0, -23.0, 11.0, 29.0, FLOOR_Z + 48.0, FLOOR_Z + 60.0)

    # Rear room: steel lockers on the east wall and a crate stack in the dead-end corner
    for i in range(3):
        y0 = PART_Y1 + 4.0 + i * 18.0
        locker.add_box_unit_uv(INNER_X - 16.0, INNER_X, y0, y0 + 18.0, FLOOR_Z, FLOOR_Z + 72.0)
    for cx0, cy0, levels in ((112.0, 96.0, 2), (112.0, 72.0, 1)):
        for lv in range(levels):
            z0 = FLOOR_Z + lv * 24.0
            crate.add_box_unit_uv(cx0, cx0 + 24.0, cy0, cy0 + 24.0, z0, z0 + 24.0)


def build_lod0(preview_manifest: dict[str, dict]) -> None:
    """Build full LOD0 enterable concrete bunker with stepped embrasures, interior, and convex collision."""
    mats = make_materials(preview_manifest)
    wall = MaterialMeshAccumulator("bunker_concrete_wall", mats["wall"])
    trim = MaterialMeshAccumulator("bunker_concrete_trim", mats["trim"])
    floor = MaterialMeshAccumulator("bunker_floor_stone", mats["floor"])
    metal = MaterialMeshAccumulator("bunker_metal_detail", mats["metal"])
    band = MaterialMeshAccumulator("bunker_concrete_band", mats["band"])
    crate = MaterialMeshAccumulator("bunker_ammo_crates", mats["crate"])
    locker = MaterialMeshAccumulator("bunker_lockers", mats["locker"])
    panel = MaterialMeshAccumulator("bunker_control_panel", mats["panel"])

    # -----------------------------------------------------------------------
    # 1. Corner vertical concrete pillars (Z = -24..112) with 45-deg chamfers
    # -----------------------------------------------------------------------
    # Front corners span X = [-192..-164] and [+164..+192], Y = [-160..-120]
    # so the 3-step front embrasures (widening to +/-160) sit strictly inside X = [-164..+164]!
    fw_poly = [
        (-HALF_X, -HALF_Y + CORNER_CH),
        (-HALF_X + CORNER_CH, -HALF_Y),
        (-164.0, -HALF_Y),
        (-164.0, -INNER_Y),
        (-HALF_X, -INNER_Y),
    ]
    fe_poly = [
        (164.0, -HALF_Y),
        (HALF_X - CORNER_CH, -HALF_Y),
        (HALF_X, -HALF_Y + CORNER_CH),
        (HALF_X, -INNER_Y),
        (164.0, -INNER_Y),
    ]
    # Rear corners span X = [-192..-152] (monolithic with blast wing) and [+152..+192] (chamfered)
    re_poly = [
        (INNER_X, INNER_Y),
        (HALF_X, INNER_Y),
        (HALF_X, HALF_Y - CORNER_CH),
        (HALF_X - CORNER_CH, HALF_Y),
        (INNER_X, HALF_Y),
    ]
    wall.add_poly_extrude(fw_poly, SINK_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_poly_extrude(fe_poly, SINK_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_poly_extrude(re_poly, SINK_Z, WALL_TOP_Z, units_per_tile=128.0)
    # Rear-West corner square so it joins flush with west blast return wing
    wall.add_box(-HALF_X, -INNER_X, INNER_Y, HALF_Y, SINK_Z, WALL_TOP_Z, units_per_tile=128.0)

    # -----------------------------------------------------------------------
    # 2. Front wall (-Y, Y = -160..-120) in 3 stepped embrasure slices
    # -----------------------------------------------------------------------
    # Slice 0: outer 12u (Y = -160..-148), openings padded +10u
    add_wall_layer_x(
        wall, -164.0, 164.0, -HALF_Y, -HALF_Y + 12.0, SINK_Z, WALL_TOP_Z,
        [(x0 - 10.0, x1 + 10.0, SLIT_Z0 - 10.0, SLIT_Z1 + 10.0) for x0, x1 in FRONT_SLITS],
    )
    # Slice 1: mid 12u (Y = -148..-136), openings padded +5u
    add_wall_layer_x(
        wall, -164.0, 164.0, -HALF_Y + 12.0, -HALF_Y + 24.0, SINK_Z, WALL_TOP_Z,
        [(x0 - 5.0, x1 + 5.0, SLIT_Z0 - 5.0, SLIT_Z1 + 5.0) for x0, x1 in FRONT_SLITS],
    )
    # Slice 2: inner throat 16u (Y = -136..-120), exact firing slit dimensions
    add_wall_layer_x(
        wall, -164.0, 164.0, -HALF_Y + 24.0, -INNER_Y, SINK_Z, WALL_TOP_Z,
        [(x0, x1, SLIT_Z0, SLIT_Z1) for x0, x1 in FRONT_SLITS],
    )
    for sx0, sx1 in FRONT_SLITS:
        add_embrasure_trim_x(trim, sx0, sx1, SLIT_Z0, SLIT_Z1, -HALF_Y, -INNER_Y, -1.0)

    # -----------------------------------------------------------------------
    # 3. West (-X) and East (+X) side walls (Y = -120..+120) in 3 stepped slices
    # -----------------------------------------------------------------------
    sy0, sy1 = SIDE_SLIT
    # West wall (X = -192..-152)
    add_wall_layer_y(
        wall, -HALF_X, -HALF_X + 12.0, -INNER_Y, INNER_Y, SINK_Z, WALL_TOP_Z,
        [(sy0 - 10.0, sy1 + 10.0, SLIT_Z0 - 10.0, SLIT_Z1 + 10.0)],
    )
    add_wall_layer_y(
        wall, -HALF_X + 12.0, -HALF_X + 24.0, -INNER_Y, INNER_Y, SINK_Z, WALL_TOP_Z,
        [(sy0 - 5.0, sy1 + 5.0, SLIT_Z0 - 5.0, SLIT_Z1 + 5.0)],
    )
    add_wall_layer_y(
        wall, -HALF_X + 24.0, -INNER_X, -INNER_Y, INNER_Y, SINK_Z, WALL_TOP_Z,
        [(sy0, sy1, SLIT_Z0, SLIT_Z1)],
    )
    add_embrasure_trim_y(trim, sy0, sy1, SLIT_Z0, SLIT_Z1, -HALF_X, -INNER_X, -1.0)

    # East wall (X = +152..+192)
    add_wall_layer_y(
        wall, HALF_X - 12.0, HALF_X, -INNER_Y, INNER_Y, SINK_Z, WALL_TOP_Z,
        [(sy0 - 10.0, sy1 + 10.0, SLIT_Z0 - 10.0, SLIT_Z1 + 10.0)],
    )
    add_wall_layer_y(
        wall, HALF_X - 24.0, HALF_X - 12.0, -INNER_Y, INNER_Y, SINK_Z, WALL_TOP_Z,
        [(sy0 - 5.0, sy1 + 5.0, SLIT_Z0 - 5.0, SLIT_Z1 + 5.0)],
    )
    add_wall_layer_y(
        wall, INNER_X, HALF_X - 24.0, -INNER_Y, INNER_Y, SINK_Z, WALL_TOP_Z,
        [(sy0, sy1, SLIT_Z0, SLIT_Z1)],
    )
    add_embrasure_trim_y(trim, sy0, sy1, SLIT_Z0, SLIT_Z1, HALF_X, INNER_X, +1.0)

    # -----------------------------------------------------------------------
    # 4. Rear wall (+Y, Y = +120..+160) with doorway at x = -140..-60, Z = FLOOR_Z..104
    # -----------------------------------------------------------------------
    # Split cleanly around doorway WITHOUT duplicating the below-door threshold box (owned by `floor`)!
    dx0, dx1 = DOOR_X
    wall.add_box(-INNER_X, dx0, INNER_Y, HALF_Y, SINK_Z, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_box(dx0, dx1, INNER_Y, HALF_Y, DOOR_Z1, WALL_TOP_Z, units_per_tile=128.0)
    wall.add_box(dx1, INNER_X, INNER_Y, HALF_Y, SINK_Z, WALL_TOP_Z, units_per_tile=128.0)
    # Stepped concrete doorway frame surround (proud on exterior +Y face, stops cleanly under Z=108 corbel)
    trim.add_box(dx0 - 6.0, dx1 + 6.0, HALF_Y, HALF_Y + 3.0, DOOR_Z1, 108.0, units_per_tile=96.0)
    trim.add_box(dx0 - 6.0, dx0, HALF_Y, HALF_Y + 2.5, FLOOR_Z, DOOR_Z1, units_per_tile=96.0)
    trim.add_box(dx1, dx1 + 6.0, HALF_Y, HALF_Y + 2.5, FLOOR_Z, DOOR_Z1, units_per_tile=96.0)
    # Heavy steel armored door jamb plate & blast-door hinge pintles
    metal.add_box(dx0, dx0 + 1.8, INNER_Y + 2.0, HALF_Y + 0.8, FLOOR_Z, DOOR_Z1, units_per_tile=48.0)
    metal.add_box(dx1 - 1.8, dx1, INNER_Y + 2.0, HALF_Y + 0.8, FLOOR_Z, DOOR_Z1, units_per_tile=48.0)
    metal.add_box(dx0 + 1.8, dx1 - 1.8, INNER_Y + 2.0, HALF_Y + 0.8, DOOR_Z1 - 2.0, DOOR_Z1, units_per_tile=48.0)
    for hz in (24.0, 78.0):
        metal.add_box(dx0 - 4.5, dx0 + 0.5, HALF_Y + 1.5, HALF_Y + 5.0, hz - 3.5, hz + 3.5, units_per_tile=32.0)
        metal.add_cylinder((dx0 - 3.0, HALF_Y + 4.5, hz), 1.6, 1.6, 8.5, segments=8, units_per_tile=32.0)

    # -----------------------------------------------------------------------
    # 5. Grounded concrete plinth footing around exterior perimeter (Z = -24..+6.5)
    # -----------------------------------------------------------------------
    # Built as exterior skirting bands so interior floor & doorway stay 100% open
    pl_out = 6.0
    pl_z_mid = PLINTH_BAND_Z
    pl_z_top = PLINTH_CAP_Z
    # Front plinth skirt (including chamfered corners)
    front_pl_bot = [
        (-HALF_X - pl_out, -HALF_Y + CORNER_CH),
        (-HALF_X + CORNER_CH, -HALF_Y - pl_out),
        (HALF_X - CORNER_CH, -HALF_Y - pl_out),
        (HALF_X + pl_out, -HALF_Y + CORNER_CH),
        (HALF_X, -HALF_Y + CORNER_CH),
        (HALF_X - CORNER_CH, -HALF_Y),
        (-HALF_X + CORNER_CH, -HALF_Y),
        (-HALF_X, -HALF_Y + CORNER_CH),
    ]
    # Use clean non-concave segments for plinth skirt (left chamfer, front straight, right chamfer, sides, rear-east)
    # Front straight plinth
    band.add_box(-HALF_X + CORNER_CH, HALF_X - CORNER_CH, -HALF_Y - pl_out, -HALF_Y, SINK_Z, pl_z_mid)
    trim.add_box(-HALF_X + CORNER_CH, HALF_X - CORNER_CH, -HALF_Y - pl_out, -HALF_Y + 0.5, pl_z_mid, pl_z_top, bevel_width=1.2, units_per_tile=96.0)
    # West straight plinth
    band.add_box(-HALF_X - pl_out, -HALF_X, -HALF_Y + CORNER_CH, HALF_Y, SINK_Z, pl_z_mid)
    trim.add_box(-HALF_X - pl_out, -HALF_X + 0.5, -HALF_Y + CORNER_CH, HALF_Y, pl_z_mid, pl_z_top, bevel_width=1.2, units_per_tile=96.0)
    # East straight plinth
    band.add_box(HALF_X, HALF_X + pl_out, -HALF_Y + CORNER_CH, HALF_Y - CORNER_CH, SINK_Z, pl_z_mid)
    trim.add_box(HALF_X - 0.5, HALF_X + pl_out, -HALF_Y + CORNER_CH, HALF_Y - CORNER_CH, pl_z_mid, pl_z_top, bevel_width=1.2, units_per_tile=96.0)
    # Rear straight plinth (starts east of vestibule ramp at x = +4..+172 so vestibule & ramp stay 100% clear!)
    rear_pl_x0 = BLAST_X1 + RAMP_LEN
    band.add_box(rear_pl_x0, HALF_X - CORNER_CH, HALF_Y, HALF_Y + pl_out, SINK_Z, pl_z_mid)
    trim.add_box(rear_pl_x0, HALF_X - CORNER_CH, HALF_Y - 0.5, HALF_Y + pl_out, pl_z_mid, pl_z_top, bevel_width=1.2, units_per_tile=96.0)
    # Chamfered corner plinth wedges (FW, FE, RE)
    c_diag = pl_out * 0.7071
    for corner_bot, corner_top in [
        (
            [
                (-HALF_X - pl_out, -HALF_Y + CORNER_CH),
                (-HALF_X + CORNER_CH, -HALF_Y - pl_out),
                (-HALF_X + CORNER_CH, -HALF_Y),
                (-HALF_X, -HALF_Y + CORNER_CH),
            ],
            [
                (-HALF_X - pl_out + 1.5, -HALF_Y + CORNER_CH),
                (-HALF_X + CORNER_CH, -HALF_Y - pl_out + 1.5),
                (-HALF_X + CORNER_CH, -HALF_Y),
                (-HALF_X, -HALF_Y + CORNER_CH),
            ],
        ),
        (
            [
                (HALF_X - CORNER_CH, -HALF_Y - pl_out),
                (HALF_X + pl_out, -HALF_Y + CORNER_CH),
                (HALF_X, -HALF_Y + CORNER_CH),
                (HALF_X - CORNER_CH, -HALF_Y),
            ],
            [
                (HALF_X - CORNER_CH, -HALF_Y - pl_out + 1.5),
                (HALF_X + pl_out - 1.5, -HALF_Y + CORNER_CH),
                (HALF_X, -HALF_Y + CORNER_CH),
                (HALF_X - CORNER_CH, -HALF_Y),
            ],
        ),
        (
            [
                (HALF_X + pl_out, HALF_Y - CORNER_CH),
                (HALF_X - CORNER_CH, HALF_Y + pl_out),
                (HALF_X - CORNER_CH, HALF_Y),
                (HALF_X, HALF_Y - CORNER_CH),
            ],
            [
                (HALF_X + pl_out - 1.5, HALF_Y - CORNER_CH),
                (HALF_X - CORNER_CH, HALF_Y + pl_out - 1.5),
                (HALF_X - CORNER_CH, HALF_Y),
                (HALF_X, HALF_Y - CORNER_CH),
            ],
        ),
    ]:
        band.add_poly_extrude(corner_bot, SINK_Z, pl_z_mid, units_per_tile=128.0)
        trim.add_frustum_poly(corner_bot, corner_top, pl_z_mid, pl_z_top, units_per_tile=96.0)
    del front_pl_bot, c_diag

    # -----------------------------------------------------------------------
    # 6. Interior stone floor, ceiling ribs, and front weapon shelf
    # -----------------------------------------------------------------------
    floor.add_box(-INNER_X, INNER_X, -INNER_Y, INNER_Y, SINK_Z, FLOOR_Z, units_per_tile=96.0)
    floor.add_box(dx0, dx1, INNER_Y, HALF_Y, SINK_Z, FLOOR_Z, units_per_tile=96.0)

    # Interior reinforced concrete ceiling beams (Z = 106..112)
    for bx in (-96.0, 0.0, 96.0):
        trim.add_box(bx - 6.0, bx + 6.0, -INNER_Y, INNER_Y, 106.0, WALL_TOP_Z, units_per_tile=96.0)

    # Interior concrete weapon shelf under the front firing slits (14u deep, Z = 42..46)
    shelf_y0, shelf_y1 = -INNER_Y, -INNER_Y + 14.0
    trim.add_box(-INNER_X + 2.0, INNER_X - 2.0, shelf_y0, shelf_y1, 42.0, 46.0, units_per_tile=96.0)
    for cx in (-132.0, -66.0, 0.0, 66.0, 132.0):
        trim.add_corbel_y(cx - 4.0, cx + 4.0, shelf_y0, shelf_y1 - 1.5, 30.0, 42.0, units_per_tile=96.0)
    # Dark steel edge wear rail & twin MG rest plates cleanly proud of shelf top (Z = 46.0)
    metal.add_box(-INNER_X + 3.0, INNER_X - 3.0, shelf_y1 - 1.2, shelf_y1 + 0.4, 44.2, 46.6, units_per_tile=48.0)
    for mx in (-90.0, 90.0):
        metal.add_box(mx - 12.0, mx + 12.0, shelf_y0 + 1.5, shelf_y1 - 1.5, 46.0, 47.0, units_per_tile=32.0)

    # -----------------------------------------------------------------------
    # 7. Exterior formwork tie-rod dimples (authentic Regelbau concrete detail)
    # -----------------------------------------------------------------------
    # Front wall dimples (above/below embrasures & on central pier)
    for fx in (-120.0, -60.0, 0.0, 60.0, 120.0):
        add_form_tie_dimple(trim, metal, (fx, -HALF_Y, 24.0), "-Y")
        add_form_tie_dimple(trim, metal, (fx, -HALF_Y, 103.5), "-Y")
    add_form_tie_dimple(trim, metal, (0.0, -HALF_Y, 68.0), "-Y")
    # Side walls dimples
    for sy in (-104.0, -76.0, 76.0, 104.0):
        for sz in (24.0, 68.0, 102.0):
            add_form_tie_dimple(trim, metal, (-HALF_X, sy, sz), "-X")
            add_form_tie_dimple(trim, metal, (HALF_X, sy, sz), "+X")
    for sy in (-24.0, 24.0):
        add_form_tie_dimple(trim, metal, (-HALF_X, sy, 24.0), "-X")
        add_form_tie_dimple(trim, metal, (HALF_X, sy, 24.0), "+X")
    # Rear wall dimples (east of doorway)
    for rx in (-24.0, 32.0, 88.0, 140.0):
        for rz in (24.0, 68.0, 102.0):
            add_form_tie_dimple(trim, metal, (rx, HALF_Y, rz), "+Y")

    # -----------------------------------------------------------------------
    # 8. Roof slab + drainage scuppers + mushroom vent & L-shaped blast wall
    # -----------------------------------------------------------------------
    build_roof_assembly(wall, trim, metal, band=band, lod1=False)
    build_blast_wall(wall, trim, floor, metal, band=band, lod1=False)

    build_interior_rooms(wall, trim, metal, crate, locker, panel)

    # Finalize render mesh objects (one per VFS material!)
    for acc in (wall, trim, floor, metal, band, crate, locker, panel):
        acc.build_object()

    # -----------------------------------------------------------------------
    # 9. Exact non-overlapping convex collision hulls (col_*)
    # -----------------------------------------------------------------------
    def col_box_bounds(label: str, x0: float, x1: float, y0: float, y1: float, z0: float, z1: float) -> None:
        prop_lib.add_col_box(
            label,
            (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)),
            (abs(x1 - x0), abs(y1 - y0), abs(z1 - z0)),
            surface="",
        )

    def col_poly_prism(label: str, poly_xy: Sequence[tuple[float, float]], z0: float, z1: float) -> None:
        pts = [(x, y, z0) for x, y in poly_xy] + [(x, y, z1) for x, y in poly_xy]
        prop_lib.add_col_hull(label, pts, surface="")

    # Floor slabs (Z = -24..FLOOR_Z) + smooth walk-in vestibule threshold ramp
    col_box_bounds("floor_interior", -INNER_X, INNER_X, -INNER_Y, INNER_Y, SINK_Z, FLOOR_Z)
    col_box_bounds("floor_threshold", dx0, dx1, INNER_Y, HALF_Y, SINK_Z, FLOOR_Z)
    col_box_bounds("floor_vestibule", BLAST_WING_X1, BLAST_X1, BLAST_Y0, BLAST_SHIELD_Y0, SINK_Z, FLOOR_Z)
    ramp_x0, ramp_x1 = BLAST_X1, BLAST_X1 + RAMP_LEN
    ramp_pts = [
        (ramp_x0, BLAST_Y0, SINK_Z),
        (ramp_x1, BLAST_Y0, SINK_Z),
        (ramp_x1, BLAST_SHIELD_Y0, SINK_Z),
        (ramp_x0, BLAST_SHIELD_Y0, SINK_Z),
        (ramp_x0, BLAST_Y0, FLOOR_Z),
        (ramp_x1, BLAST_Y0, 0.5),
        (ramp_x1, BLAST_SHIELD_Y0, 0.5),
        (ramp_x0, BLAST_SHIELD_Y0, FLOOR_Z),
    ]
    prop_lib.add_col_hull("floor_vestibule_ramp", ramp_pts, surface="")

    # Front wall (Y = -160..-120, Z = -24..112) split cleanly around twin slits (-150..-30, +30..+150, Z = 56..84)
    col_poly_prism(
        "front_corner_w",
        [(-HALF_X, -HALF_Y + CORNER_CH), (-HALF_X + CORNER_CH, -HALF_Y), (-150.0, -HALF_Y), (-150.0, -INNER_Y), (-HALF_X, -INNER_Y)],
        SINK_Z, WALL_TOP_Z,
    )
    col_poly_prism(
        "front_corner_e",
        [(150.0, -HALF_Y), (HALF_X - CORNER_CH, -HALF_Y), (HALF_X, -HALF_Y + CORNER_CH), (HALF_X, -INNER_Y), (150.0, -INNER_Y)],
        SINK_Z, WALL_TOP_Z,
    )
    col_box_bounds("front_pier_mid", -30.0, 30.0, -HALF_Y, -INNER_Y, SINK_Z, WALL_TOP_Z)
    col_box_bounds("front_slit_w_sill", -150.0, -30.0, -HALF_Y, -INNER_Y, SINK_Z, SLIT_Z0)
    col_box_bounds("front_slit_w_lintel", -150.0, -30.0, -HALF_Y, -INNER_Y, SLIT_Z1, WALL_TOP_Z)
    col_box_bounds("front_slit_e_sill", 30.0, 150.0, -HALF_Y, -INNER_Y, SINK_Z, SLIT_Z0)
    col_box_bounds("front_slit_e_lintel", 30.0, 150.0, -HALF_Y, -INNER_Y, SLIT_Z1, WALL_TOP_Z)

    # Rear wall (Y = +120..+160, Z = -24..112) split cleanly around doorway (-140..-60, Z = 0..104)
    col_box_bounds("rear_west", -HALF_X, dx0, INNER_Y, HALF_Y, SINK_Z, WALL_TOP_Z)
    col_box_bounds("rear_door_lintel", dx0, dx1, INNER_Y, HALF_Y, DOOR_Z1, WALL_TOP_Z)
    col_poly_prism(
        "rear_east",
        [(dx1, INNER_Y), (HALF_X, INNER_Y), (HALF_X, HALF_Y - CORNER_CH), (HALF_X - CORNER_CH, HALF_Y), (dx1, HALF_Y)],
        SINK_Z, WALL_TOP_Z,
    )

    # West side wall (X = -192..-152, Y = -120..+120, Z = -24..112) split around slit (Y = -48..+48, Z = 56..84)
    col_box_bounds("west_front", -HALF_X, -INNER_X, -INNER_Y, sy0, SINK_Z, WALL_TOP_Z)
    col_box_bounds("west_rear", -HALF_X, -INNER_X, sy1, INNER_Y, SINK_Z, WALL_TOP_Z)
    col_box_bounds("west_slit_sill", -HALF_X, -INNER_X, sy0, sy1, SINK_Z, SLIT_Z0)
    col_box_bounds("west_slit_lintel", -HALF_X, -INNER_X, sy0, sy1, SLIT_Z1, WALL_TOP_Z)

    # East side wall (X = +152..+192, Y = -120..+120, Z = -24..112) split around slit (Y = -48..+48, Z = 56..84)
    col_box_bounds("east_front", INNER_X, HALF_X, -INNER_Y, sy0, SINK_Z, WALL_TOP_Z)
    col_box_bounds("east_rear", INNER_X, HALF_X, sy1, INNER_Y, SINK_Z, WALL_TOP_Z)
    col_box_bounds("east_slit_sill", INNER_X, HALF_X, sy0, sy1, SINK_Z, SLIT_Z0)
    col_box_bounds("east_slit_lintel", INNER_X, HALF_X, sy0, sy1, SLIT_Z1, WALL_TOP_Z)

    # Overhanging bevelled roof slab (Z = 112..128) — exact convex 24-vertex octagonal bevel hull
    roof_outer = chamfered_rect(-ROOF_X, ROOF_X, -ROOF_Y, ROOF_Y, ROOF_CH, ROOF_CH, ROOF_CH, ROOF_CH)
    roof_top = chamfered_rect(
        -ROOF_X + 9.0, ROOF_X - 9.0, -ROOF_Y + 9.0, ROOF_Y - 9.0,
        ROOF_CH - 3.0, ROOF_CH - 3.0, ROOF_CH - 3.0, ROOF_CH - 3.0,
    )
    roof_pts = (
        [(x, y, WALL_TOP_Z) for x, y in roof_outer]
        + [(x, y, 120.0) for x, y in roof_outer]
        + [(x, y, ROOF_TOP_Z) for x, y in roof_top]
    )
    prop_lib.add_col_hull("roof_slab", roof_pts, surface="")

    # L-shaped blast wall (Z = -24..112) — zero overlap with roof slab or rear wall!
    col_box_bounds("blast_wing", BLAST_X0, BLAST_WING_X1, BLAST_Y0, BLAST_SHIELD_Y0, SINK_Z, WALL_TOP_Z)
    col_poly_prism(
        "blast_shield",
        chamfered_rect(BLAST_X0, BLAST_X1, BLAST_SHIELD_Y0, BLAST_Y1, 0.0, 0.0, 0.0, BLAST_CH),
        SINK_Z, WALL_TOP_Z,
    )

    # Interior partition split around its doorway (Z = 4..104 clear)
    px0, px1 = PART_DOOR_X
    col_box_bounds("partition_w", -INNER_X, px0, PART_Y0, PART_Y1, FLOOR_Z, WALL_TOP_Z)
    col_box_bounds("partition_e", px1, INNER_X, PART_Y0, PART_Y1, FLOOR_Z, WALL_TOP_Z)
    col_box_bounds("partition_lintel", px0, px1, PART_Y0, PART_Y1, DOOR_Z1, WALL_TOP_Z)
    # Firing steps
    for i, (sx0, sx1) in enumerate(FRONT_SLITS):
        col_box_bounds(f"step_front_{i}", sx0, sx1, -INNER_Y, -INNER_Y + 28.0, FLOOR_Z, FIRE_STEP_Z)
    for i, sgn in enumerate((-1.0, 1.0)):
        xa, xb = sorted((sgn * INNER_X, sgn * (INNER_X - 24.0)))
        col_box_bounds(f"step_side_{i}", xa, xb, sy0, sy1, FLOOR_Z, FIRE_STEP_Z)
    # Cover masses (crates are wood, lockers metal)
    def col_surf(label: str, surf: str, x0: float, x1: float, y0: float, y1: float, z0: float, z1: float) -> None:
        prop_lib.add_col_box(
            label,
            (0.5 * (x0 + x1), 0.5 * (y0 + y1), 0.5 * (z0 + z1)),
            (abs(x1 - x0), abs(y1 - y0), abs(z1 - z0)),
            surface=surf,
        )

    col_surf("crates_tall", "wood", -44.0, -20.0, 8.0, 32.0, FLOOR_Z, FLOOR_Z + 48.0)
    col_surf("crates_low", "wood", -20.0, 4.0, 8.0, 32.0, FLOOR_Z, FLOOR_Z + 24.0)
    col_surf("crates_top", "wood", -41.0, -23.0, 11.0, 29.0, FLOOR_Z + 48.0, FLOOR_Z + 60.0)
    col_surf("lockers", "metal", INNER_X - 16.0, INNER_X, PART_Y1 + 4.0, PART_Y1 + 58.0, FLOOR_Z, FLOOR_Z + 72.0)
    col_surf("rear_crates_tall", "wood", 112.0, 136.0, 96.0, 120.0, FLOOR_Z, FLOOR_Z + 48.0)
    col_surf("rear_crates_low", "wood", 112.0, 136.0, 72.0, 96.0, FLOOR_Z, FLOOR_Z + 24.0)


def build_lod1(preview_manifest: dict[str, dict]) -> None:
    """Build simplified closed exterior LOD1 shell (~25% tris, ZERO col_* nodes)."""
    mats = make_materials(preview_manifest)
    wall = MaterialMeshAccumulator("bunker_lod1_wall", mats["wall"])
    trim = MaterialMeshAccumulator("bunker_lod1_trim", mats["trim"])
    floor = MaterialMeshAccumulator("bunker_lod1_floor", mats["floor"])
    metal = MaterialMeshAccumulator("bunker_lod1_metal", mats["metal"])
    band = MaterialMeshAccumulator("bunker_lod1_band", mats["band"])

    # Simplified plinth band (Z = -24..+6.5) + closed chamfered main bunker body resting cleanly on top (Z = 6.5..112)
    pl_top = PLINTH_CAP_Z
    plinth_poly = chamfered_rect(-HALF_X - 5.0, HALF_X + 5.0, -HALF_Y - 5.0, HALF_Y + 5.0, CORNER_CH + 1.5, CORNER_CH + 1.5, CORNER_CH + 1.5, 0.0)
    band.add_poly_extrude(plinth_poly, SINK_Z, pl_top, units_per_tile=128.0)

    body_poly = chamfered_rect(-HALF_X, HALF_X, -HALF_Y, HALF_Y, CORNER_CH, CORNER_CH, CORNER_CH, 0.0)
    wall.add_poly_extrude(body_poly, pl_top, WALL_TOP_Z, units_per_tile=128.0)

    # Simplified firing slit frames + dark slit cards so silhouette reads identically at distance
    for sx0, sx1 in FRONT_SLITS:
        trim.add_box(sx0 - 12.0, sx1 + 12.0, -HALF_Y - 2.5, -HALF_Y, SLIT_Z0 - 12.0, SLIT_Z1 + 12.0, units_per_tile=96.0)
        metal.add_box(sx0, sx1, -HALF_Y - 3.2, -HALF_Y - 2.5, SLIT_Z0, SLIT_Z1, units_per_tile=64.0)
    sy0, sy1 = SIDE_SLIT
    for sign in (-1.0, 1.0):
        x_a = sign * HALF_X
        x_b = sign * (HALF_X + 2.5)
        trim.add_box(min(x_a, x_b), max(x_a, x_b), sy0 - 12.0, sy1 + 12.0, SLIT_Z0 - 12.0, SLIT_Z1 + 12.0, units_per_tile=96.0)
        x_c = sign * (HALF_X + 3.2)
        metal.add_box(min(x_b, x_c), max(x_b, x_c), sy0, sy1, SLIT_Z0, SLIT_Z1, units_per_tile=64.0)
    # Rear doorway dark recess marker (sits cleanly above plinth top with zero coplanar overlap)
    dx0, dx1 = DOOR_X
    trim.add_box(dx0 - 6.0, dx1 + 6.0, HALF_Y, HALF_Y + 2.5, pl_top, DOOR_Z1 + 6.0, units_per_tile=96.0)
    metal.add_box(dx0, dx1, HALF_Y + 2.5, HALF_Y + 3.2, pl_top + 0.5, DOOR_Z1, units_per_tile=64.0)

    # Roof & blast wall (simplified LOD1 variants)
    build_roof_assembly(wall, trim, metal, band=band, lod1=True)
    build_blast_wall(wall, trim, floor, metal, band=band, lod1=True)

    for acc in (wall, trim, floor, metal, band):
        acc.build_object()


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # --- LOD0 ---
    prop_lib.reset_scene()
    build_lod0(preview_manifest)

    if not args.skip_preview:
        prop_lib.render_preview_sheet(
            PROP_DIR / "preview.png",
            panel_size=384,
            samples=16,
            show_collision_panel=True,
        )

    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # --- LOD1 ---
    prop_lib.reset_scene()
    build_lod1(preview_manifest)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
