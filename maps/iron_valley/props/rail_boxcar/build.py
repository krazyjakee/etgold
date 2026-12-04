#!/usr/bin/env python3
"""Blender Python build script for Iron Valley static prop: rail_boxcar.

WWII European enclosed wooden freight boxcar (Gueterwagen) in id Tech 3 Z-up
coordinates (32 units = 1 m, ground at Z = 0, forward axis +X).
Dimensions: 384 x 112 x 148u.

Usage:
    blender --background --python maps/iron_valley/props/rail_boxcar/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rail_boxcar/textures.json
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

# Master dimensions (id Tech 3 Z-up, 32u = 1m)
TOTAL_LEN = 384.0       # X: -192 .. +192 (buffer face to buffer face)
BODY_LEN = 344.0        # X: -172 .. +172
BODY_HALF_X = BODY_LEN * 0.5
BODY_WIDTH = 96.0       # Y: -48 .. +48 (main timber body outer face)
BODY_HALF_Y = BODY_WIDTH * 0.5
CHASSIS_Z0 = 24.5
CHASSIS_Z1 = 36.0
BODY_Z0 = 36.0
BODY_Z1 = 132.0
ROOF_HALF_X = 178.0     # 6u roof overhang at each end
ROOF_HALF_Y = 55.6      # Outer roof shell; eave drip trim reaches exact +/-56.0 (width 112u)
ROOF_EAVE_Z = 133.2
ROOF_CROWN_Z = 147.55   # Raised standing-seam ribs reach exact 148.0u
ROOF_ARCH_DROP = ROOF_CROWN_Z - ROOF_EAVE_Z  # 14.35u barrel arch rise
ROOF_THICK = 2.6

AXLE_X = 106.0          # 212u wheelbase
WHEEL_CENTER_Z = 15.0
WHEEL_FLANGE_R = 15.0   # Bottom touches Z = 0.0 exactly
WHEEL_TREAD_R = 14.0
WHEEL_GAUGE_Y = 25.0    # ~48u gauge
BUFFER_Y = 28.0         # Twin European buffer spacing (56u)
BUFFER_Z = 32.5
HEADSTOCK_X = 173.0
BUFFER_TIP_X = 192.0    # Exact +/-192 -> 384u total length


def roof_z_at(y: float) -> float:
    """Top outer surface Z of the barrel-arched roof at lateral coordinate y."""
    t = max(-1.0, min(1.0, y / ROOF_HALF_Y))
    return ROOF_CROWN_Z - ROOF_ARCH_DROP * (t * t)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


class MaterialMeshAccumulator:
    """Accumulates geometry into one BMesh per material so render_primitives stays tiny."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_uv_to_faces(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        uv_mode: str = "box",
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        uv_bounds: tuple[float, float, float, float] | None = None,
    ) -> None:
        inv = 1.0 / max(1e-4, float(units_per_tile))
        ou, ov = uv_offset
        for face in faces:
            face.normal_update()
            n = face.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            for loop in face.loops:
                co = loop.vert.co
                if uv_mode == "wood_vertical_m06a":
                    # wood_m06a has horizontal planks along U with a vertical seam at U=0.5.
                    # Rotate 90 deg and map Z into [0.04, 0.44] (one clean plank column)
                    # so planks run vertically on walls with zero cross-seam!
                    z_norm = max(0.0, min(1.0, (co.z - BODY_Z0) / (ROOF_CROWN_Z - BODY_Z0)))
                    u = 0.04 + 0.40 * z_norm
                    if ax >= ay and ax >= az:
                        v = co.y * inv + ov
                    elif ay >= ax and ay >= az:
                        v = co.x * inv + ov
                    else:
                        v = co.x * inv + ov
                    loop[self.uv_layer].uv = (u, v)
                elif uv_mode == "door_fit_c01":
                    # wood_c01 has crisp weathered vertical planks in V=[0.18, 0.90]
                    # (avoiding the pale bleached bottom band below V=0.14).
                    if uv_bounds is not None:
                        x0, x1, z0, z1 = uv_bounds
                        u = (co.x - x0) / max(1e-4, (x1 - x0)) * 1.25 + ou
                        v = 0.18 + 0.72 * max(0.0, min(1.0, (co.z - z0) / max(1e-4, (z1 - z0))))
                    else:
                        u = co.x * inv + ou
                        v = 0.18 + 0.72 * max(0.0, min(1.0, (co.z - BODY_Z0) / (BODY_Z1 - BODY_Z0)))
                    loop[self.uv_layer].uv = (u, v)
                elif uv_mode == "roof_arch":
                    # mroof_m01a corrugations run along V -> map U along X, V along Y/arch
                    # so corrugations shed water cleanly over the barrel arch!
                    u = co.x * inv + ou
                    # Approximate arc length from center
                    y_abs = abs(co.y)
                    arc = math.copysign(
                        y_abs * (1.0 + 0.032 * (y_abs / ROOF_HALF_Y) ** 2),
                        co.y,
                    )
                    v = arc * inv + ov
                    loop[self.uv_layer].uv = (u, v)
                elif uv_mode == "box_rot90":
                    if az >= ax and az >= ay:
                        u, v = co.y * inv + ou, co.x * inv + ov
                    elif ax >= ay:
                        u, v = co.z * inv + ou, co.y * inv + ov
                    else:
                        u, v = co.z * inv + ou, co.x * inv + ov
                    loop[self.uv_layer].uv = (u, v)
                else:
                    if az >= ax and az >= ay:
                        u, v = co.x * inv + ou, co.y * inv + ov
                    elif ax >= ay:
                        u, v = co.y * inv + ou, co.z * inv + ov
                    else:
                        u, v = co.x * inv + ou, co.z * inv + ov
                    loop[self.uv_layer].uv = (u, v)

    def add_box(
        self,
        center: Sequence[float],
        size: Sequence[float],
        *,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        bevel_width: float = 0.0,
        uv_mode: str = "box",
        units_per_tile: float = 96.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        uv_bounds: tuple[float, float, float, float] | None = None,
    ) -> None:
        sub = bmesh.new()
        bmesh.ops.create_cube(sub, size=1.0)
        scale_mat = Matrix.Diagonal((float(size[0]), float(size[1]), float(size[2]), 1.0))
        bmesh.ops.transform(sub, matrix=scale_mat, verts=sub.verts)
        if bevel_width > 0.0:
            bmesh.ops.bevel(
                sub,
                geom=list(sub.edges),
                offset=float(bevel_width),
                segments=1,
                affect="EDGES",
                clamp_overlap=True,
            )
        rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_mat = Matrix.Translation(Vector(center))
        bmesh.ops.transform(sub, matrix=trans_mat @ rot_mat, verts=sub.verts)
        self._merge_sub_bmesh(
            sub,
            uv_mode=uv_mode,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            uv_bounds=uv_bounds,
        )

    def add_strut(
        self,
        p0: Sequence[float],
        p1: Sequence[float],
        width: float,
        depth: float,
        *,
        up_hint: Sequence[float] = (0.0, 1.0, 0.0),
        uv_mode: str = "box",
        units_per_tile: float = 64.0,
    ) -> None:
        """Add an oriented rectangular beam connecting p0 to p1."""
        v0 = Vector(p0)
        v1 = Vector(p1)
        d = v1 - v0
        length = d.length
        if length < 1e-4:
            return
        axis_x = d.normalized()
        hint = Vector(up_hint)
        if abs(axis_x.dot(hint)) > 0.99:
            hint = Vector((0.0, 0.0, 1.0))
        axis_z = axis_x.cross(hint).normalized()
        axis_y = axis_z.cross(axis_x).normalized()

        rot = Matrix(
            (
                (axis_x.x, axis_y.x, axis_z.x, 0.0),
                (axis_x.y, axis_y.y, axis_z.y, 0.0),
                (axis_x.z, axis_y.z, axis_z.z, 0.0),
                (0.0, 0.0, 0.0, 1.0),
            )
        )
        mid = (v0 + v1) * 0.5
        sub = bmesh.new()
        bmesh.ops.create_cube(sub, size=1.0)
        bmesh.ops.transform(sub, matrix=Matrix.Diagonal((length, depth, width, 1.0)), verts=sub.verts)
        bmesh.ops.transform(sub, matrix=Matrix.Translation(mid) @ rot, verts=sub.verts)
        self._merge_sub_bmesh(sub, uv_mode=uv_mode, units_per_tile=units_per_tile)

    def add_cylinder(
        self,
        center: Sequence[float],
        radius: float,
        height: float,
        *,
        radius_top: float | None = None,
        segments: int = 12,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        uv_mode: str = "box",
        units_per_tile: float = 64.0,
    ) -> None:
        sub = bmesh.new()
        bmesh.ops.create_cone(
            sub,
            cap_ends=True,
            cap_tris=False,
            segments=int(segments),
            radius1=float(radius),
            radius2=float(radius if radius_top is None else radius_top),
            depth=float(height),
        )
        rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_mat = Matrix.Translation(Vector(center))
        bmesh.ops.transform(sub, matrix=trans_mat @ rot_mat, verts=sub.verts)
        self._merge_sub_bmesh(sub, uv_mode=uv_mode, units_per_tile=units_per_tile)

    def add_hollow_ring(
        self,
        center: Sequence[float],
        r_outer: float,
        r_inner: float,
        thickness: float,
        *,
        segments: int = 16,
        axis: str = "Y",
        units_per_tile: float = 48.0,
    ) -> None:
        """Create a solid hollow ring/tire centered at `center` aligned along `axis` ('X', 'Y', or 'Z')."""
        sub = bmesh.new()
        half_t = thickness * 0.5
        rings = []
        for s_t in (-half_t, half_t):
            outer_v = []
            inner_v = []
            for i in range(segments):
                ang = (2.0 * math.pi * i) / segments
                ca, sa = math.cos(ang), math.sin(ang)
                if axis == "Y":
                    p_out = (ca * r_outer, s_t, sa * r_outer)
                    p_in = (ca * r_inner, s_t, sa * r_inner)
                elif axis == "X":
                    p_out = (s_t, ca * r_outer, sa * r_outer)
                    p_in = (s_t, ca * r_inner, sa * r_inner)
                else:
                    p_out = (ca * r_outer, sa * r_outer, s_t)
                    p_in = (ca * r_inner, sa * r_inner, s_t)
                outer_v.append(sub.verts.new(p_out))
                inner_v.append(sub.verts.new(p_in))
            rings.append((outer_v, inner_v))

        out0, in0 = rings[0]
        out1, in1 = rings[1]
        for i in range(segments):
            j = (i + 1) % segments
            sub.faces.new((out0[i], out0[j], out1[j], out1[i]))
            sub.faces.new((in0[j], in0[i], in1[i], in1[j]))
            sub.faces.new((in0[i], out0[i], out0[j], in0[j]))
            sub.faces.new((out1[i], in1[i], in1[j], out1[j]))

        bmesh.ops.recalc_face_normals(sub, faces=sub.faces)
        bmesh.ops.transform(sub, matrix=Matrix.Translation(Vector(center)), verts=sub.verts)
        self._merge_sub_bmesh(sub, uv_mode="box", units_per_tile=units_per_tile)

    def add_extruded_yz_profile(
        self,
        profile_yz: list[tuple[float, float]],
        x0: float,
        x1: float,
        *,
        uv_mode: str = "box",
        units_per_tile: float = 96.0,
    ) -> None:
        """Extrude a closed 2D polygon in the YZ plane along X from x0 to x1."""
        sub = bmesh.new()
        n = len(profile_yz)
        v_back = [sub.verts.new((x0, y, z)) for (y, z) in profile_yz]
        v_front = [sub.verts.new((x1, y, z)) for (y, z) in profile_yz]
        # End caps
        sub.faces.new(list(reversed(v_back)))
        sub.faces.new(v_front)
        # Side quads
        for i in range(n):
            j = (i + 1) % n
            sub.faces.new((v_back[i], v_back[j], v_front[j], v_front[i]))
        bmesh.ops.recalc_face_normals(sub, faces=sub.faces)
        self._merge_sub_bmesh(sub, uv_mode=uv_mode, units_per_tile=units_per_tile)

    def add_arch_shell(
        self,
        x0: float,
        x1: float,
        half_y: float,
        z_offset: float,
        thickness: float,
        *,
        segments: int = 12,
        uv_mode: str = "roof_arch",
        units_per_tile: float = 96.0,
    ) -> None:
        """Build a solid curved barrel-arch shell extruded along X from x0 to x1."""
        top_pts: list[tuple[float, float]] = []
        bot_pts: list[tuple[float, float]] = []
        for i in range(segments + 1):
            frac = -1.0 + 2.0 * (i / segments)
            y = frac * half_y
            zt = roof_z_at(y) + z_offset
            # Compute outward normal approx for uniform arch thickness
            dz_dy = -2.0 * ROOF_ARCH_DROP * y / (ROOF_HALF_Y * ROOF_HALF_Y)
            ny = -dz_dy
            nz = 1.0
            nlen = math.hypot(ny, nz)
            ny /= nlen
            nz /= nlen
            top_pts.append((y, zt))
            bot_pts.append((y - ny * thickness, zt - nz * thickness))

        sub = bmesh.new()
        vt0 = [sub.verts.new((x0, y, z)) for (y, z) in top_pts]
        vt1 = [sub.verts.new((x1, y, z)) for (y, z) in top_pts]
        vb0 = [sub.verts.new((x0, y, z)) for (y, z) in bot_pts]
        vb1 = [sub.verts.new((x1, y, z)) for (y, z) in bot_pts]

        for i in range(segments):
            # Top & bottom skin
            sub.faces.new((vt0[i], vt1[i], vt1[i + 1], vt0[i + 1]))
            sub.faces.new((vb0[i + 1], vb1[i + 1], vb1[i], vb0[i]))
            # End fascia strips (clean quads, no concave n-gons)
            sub.faces.new((vb0[i], vt0[i], vt0[i + 1], vb0[i + 1]))
            sub.faces.new((vt1[i], vb1[i], vb1[i + 1], vt1[i + 1]))

        # Left and right eave edge caps
        sub.faces.new((vb0[0], vb1[0], vt1[0], vt0[0]))
        sub.faces.new((vt0[-1], vt1[-1], vb1[-1], vb0[-1]))

        bmesh.ops.recalc_face_normals(sub, faces=sub.faces)
        self._merge_sub_bmesh(sub, uv_mode=uv_mode, units_per_tile=units_per_tile)

    def _merge_sub_bmesh(
        self,
        sub: bmesh.BMesh,
        *,
        uv_mode: str = "box",
        units_per_tile: float = 96.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        uv_bounds: tuple[float, float, float, float] | None = None,
    ) -> None:
        bmesh.ops.recalc_face_normals(sub, faces=sub.faces)
        vert_map: dict[bmesh.types.BMVert, bmesh.types.BMVert] = {}
        for v in sub.verts:
            vert_map[v] = self.bm.verts.new(v.co)
        new_faces: list[bmesh.types.BMFace] = []
        for f in sub.faces:
            try:
                nf = self.bm.faces.new([vert_map[v] for v in f.verts])
                new_faces.append(nf)
            except ValueError:
                pass
        sub.free()
        self._apply_uv_to_faces(
            new_faces,
            uv_mode=uv_mode,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            uv_bounds=uv_bounds,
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


def build_wheel_assembly(
    m_iron: MaterialMeshAccumulator,
    m_steel: MaterialMeshAccumulator,
    axle_x: float,
    *,
    lod1: bool,
) -> None:
    """Build one complete 2-wheel rail axle, spoked wheels, axle boxes, W-irons, and leaf springs."""
    if lod1:
        # Simplified axle + solid disc wheels (no spokes/springs)
        m_iron.add_cylinder(
            center=(axle_x, 0.0, WHEEL_CENTER_Z),
            radius=2.8,
            height=72.0,
            segments=8,
            rotation_deg=(90.0, 0.0, 0.0),
            units_per_tile=48.0,
        )
        for sy in (-1.0, 1.0):
            m_iron.add_cylinder(
                center=(axle_x, sy * WHEEL_GAUGE_Y, WHEEL_CENTER_Z),
                radius=WHEEL_FLANGE_R,
                height=5.2,
                segments=12,
                rotation_deg=(90.0, 0.0, 0.0),
                units_per_tile=48.0,
            )
            m_steel.add_box(
                center=(axle_x, sy * 34.5, 19.0),
                size=(10.0, 8.0, 14.0),
                units_per_tile=48.0,
            )
        return

    # Full LOD0 axle shaft
    m_iron.add_cylinder(
        center=(axle_x, 0.0, WHEEL_CENTER_Z),
        radius=2.7,
        height=74.0,
        segments=8,
        rotation_deg=(90.0, 0.0, 0.0),
        units_per_tile=48.0,
    )

    for sy in (-1.0, 1.0):
        wy = sy * WHEEL_GAUGE_Y
        # Flanged steel wheel tire (outer tread + inner taller flange touching Z = 0)
        m_iron.add_hollow_ring(
            center=(axle_x, wy, WHEEL_CENTER_Z),
            r_outer=WHEEL_TREAD_R,
            r_inner=11.0,
            thickness=4.4,
            segments=12,
            axis="Y",
            units_per_tile=48.0,
        )
        m_iron.add_hollow_ring(
            center=(axle_x, wy - sy * 2.2, WHEEL_CENTER_Z),
            r_outer=WHEEL_FLANGE_R,
            r_inner=11.0,
            thickness=1.2,
            segments=12,
            axis="Y",
            units_per_tile=48.0,
        )
        # Central cast-iron hub
        m_iron.add_cylinder(
            center=(axle_x, wy, WHEEL_CENTER_Z),
            radius=4.3,
            height=5.4,
            segments=10,
            rotation_deg=(90.0, 0.0, 0.0),
            units_per_tile=32.0,
        )
        # 8 radial cast-iron spokes
        for k in range(8):
            ang = (math.pi * k) / 4.0 + 0.19
            ca, sa = math.cos(ang), math.sin(ang)
            p0 = (axle_x + ca * 3.6, wy, WHEEL_CENTER_Z + sa * 3.6)
            p1 = (axle_x + ca * 11.4, wy, WHEEL_CENTER_Z + sa * 11.4)
            m_iron.add_strut(p0, p1, width=1.6, depth=1.9, up_hint=(0.0, 1.0, 0.0), units_per_tile=32.0)

        # Brake shoes hugging front & rear of wheel tread
        for sx in (-1.0, 1.0):
            m_iron.add_box(
                center=(axle_x + sx * 14.8, wy, WHEEL_CENTER_Z - 1.5),
                size=(2.4, 3.6, 8.5),
                rotation_deg=(0.0, sx * 12.0, 0.0),
                units_per_tile=32.0,
            )

        # Cast-iron axle journal box outside wheel
        box_y = sy * 35.5
        m_iron.add_box(
            center=(axle_x, box_y, WHEEL_CENTER_Z),
            size=(9.0, 8.0, 9.6),
            units_per_tile=32.0,
        )
        # Journal box front cover cap
        m_steel.add_box(
            center=(axle_x, box_y + sy * 4.1, WHEEL_CENTER_Z - 0.4),
            size=(6.2, 1.6, 6.4),
            units_per_tile=32.0,
        )

        # W-iron hornplate axle guards descending from solebar around axle box
        guard_y = sy * 35.5
        for sx in (-1.0, 1.0):
            # Vertical slide cheek beside axle box
            m_steel.add_box(
                center=(axle_x + sx * 5.4, guard_y, 17.5),
                size=(1.8, 2.2, 16.0),
                units_per_tile=48.0,
            )
            # Flared diagonal wing up to solebar
            m_steel.add_strut(
                (axle_x + sx * 5.6, guard_y, 10.5),
                (axle_x + sx * 19.0, guard_y, 25.0),
                width=2.0,
                depth=2.0,
                up_hint=(0.0, 1.0, 0.0),
                units_per_tile=48.0,
            )
        # Bottom tie bar under axle box
        m_steel.add_box(
            center=(axle_x, guard_y, 9.6),
            size=(13.5, 2.0, 1.6),
            units_per_tile=48.0,
        )

        # Multi-leaf semi-elliptical spring pack perched above axle box
        # 4 stepped spring leaves for crisp readable silhouette
        leaf_specs = [
            (36.0, 23.6, 1.3),
            (29.0, 22.3, 1.2),
            (21.0, 21.1, 1.2),
            (13.0, 20.0, 1.1),
        ]
        for l_len, l_z, l_h in leaf_specs:
            m_iron.add_box(
                center=(axle_x, guard_y, l_z),
                size=(l_len, 4.0, l_h),
                units_per_tile=48.0,
            )
        # Center spring clamp buckle
        m_steel.add_box(
            center=(axle_x, guard_y, 21.8),
            size=(4.6, 4.8, 5.2),
            units_per_tile=32.0,
        )
        # Spring hanger shackles up to chassis solebar
        for sx in (-1.0, 1.0):
            m_iron.add_box(
                center=(axle_x + sx * 18.2, guard_y, 24.4),
                size=(2.6, 4.2, 3.6),
                units_per_tile=32.0,
            )


def build_end_buffers_and_couplings(
    m_iron: MaterialMeshAccumulator,
    m_steel: MaterialMeshAccumulator,
    sx: float,
    *,
    lod1: bool,
) -> None:
    """Build twin round steel buffers, center coupling hook/chain, and corner shunter steps at +/-X end."""
    # Twin round steel buffers (at Y = +/-28u, Z = 32.5u)
    for sy in (-1.0, 1.0):
        by = sy * BUFFER_Y
        if lod1:
            m_iron.add_cylinder(
                center=(sx * (HEADSTOCK_X + 8.0), by, BUFFER_Z),
                radius=3.4,
                height=16.0,
                segments=6,
                rotation_deg=(0.0, 90.0, 0.0),
                units_per_tile=48.0,
            )
            m_iron.add_cylinder(
                center=(sx * (BUFFER_TIP_X - 1.2), by, BUFFER_Z),
                radius=6.2,
                height=2.4,
                segments=8,
                rotation_deg=(0.0, 90.0, 0.0),
                units_per_tile=48.0,
            )
            continue

        # Bolted square mounting flange against headstock
        m_steel.add_box(
            center=(sx * (HEADSTOCK_X + 1.5), by, BUFFER_Z),
            size=(2.4, 11.2, 11.2),
            units_per_tile=32.0,
        )
        # Conical outer buffer housing sleeve
        r1 = 4.6 if sx > 0 else 3.3
        r2 = 3.3 if sx > 0 else 4.6
        m_steel.add_cylinder(
            center=(sx * (HEADSTOCK_X + 6.8), by, BUFFER_Z),
            radius=r1,
            radius_top=r2,
            height=9.2,
            segments=10,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        # Inner plunger shaft
        m_iron.add_cylinder(
            center=(sx * (HEADSTOCK_X + 13.8), by, BUFFER_Z),
            radius=2.5,
            height=6.6,
            segments=8,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        # Round slightly-chamfered steel buffer head disc (exact tip at +/-192u)
        m_iron.add_cylinder(
            center=(sx * (BUFFER_TIP_X - 1.4), by, BUFFER_Z),
            radius=6.4,
            height=2.8,
            segments=12,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        # End shunter's foot step below each buffer
        step_x = sx * (HEADSTOCK_X + 4.5)
        m_steel.add_box(
            center=(step_x, by, 17.5),
            size=(7.0, 12.5, 1.6),
            units_per_tile=48.0,
        )
        for dy in (-4.8, 4.8):
            m_steel.add_box(
                center=(sx * (HEADSTOCK_X + 1.5), by + dy, 21.5),
                size=(1.4, 1.4, 8.5),
                units_per_tile=48.0,
            )

    if lod1:
        return

    # Center drawbar plate + forged coupling hook + hanging screw-coupling loop
    m_steel.add_box(
        center=(sx * (HEADSTOCK_X + 1.2), 0.0, BUFFER_Z),
        size=(2.4, 10.5, 8.5),
        units_per_tile=32.0,
    )
    # Drawbar shank
    m_iron.add_box(
        center=(sx * (HEADSTOCK_X + 4.8), 0.0, BUFFER_Z),
        size=(6.4, 2.2, 3.2),
        units_per_tile=32.0,
    )
    # Hook upturned tip
    m_iron.add_box(
        center=(sx * (HEADSTOCK_X + 7.6), 0.0, BUFFER_Z + 2.0),
        size=(2.4, 2.0, 4.8),
        rotation_deg=(0.0, -sx * 18.0, 0.0),
        units_per_tile=32.0,
    )
    # Hanging coupling link chain / screw loop
    chain_x = sx * (HEADSTOCK_X + 6.4)
    for dy in (-1.8, 1.8):
        m_iron.add_box(
            center=(chain_x, dy, BUFFER_Z - 6.8),
            size=(1.4, 1.1, 10.5),
            units_per_tile=32.0,
        )
    m_iron.add_box(
        center=(chain_x, 0.0, BUFFER_Z - 12.0),
        size=(1.6, 4.8, 1.4),
        units_per_tile=32.0,
    )
    # Coupling screw handle bar
    m_iron.add_box(
        center=(chain_x + sx * 1.2, 0.0, BUFFER_Z - 6.8),
        size=(3.8, 5.2, 1.3),
        units_per_tile=32.0,
    )


def build_louver_vent(
    m_steel: MaterialMeshAccumulator,
    m_iron: MaterialMeshAccumulator,
    center: Sequence[float],
    width: float,
    height: float,
    *,
    normal_axis: str,  # "+Y", "-Y", "+X", "-X"
    slats: int = 5,
) -> None:
    """Build a crisp 3D steel-framed louvered ventilation shutter."""
    cx, cy, cz = center
    frame_t = 1.8
    depth = 2.6

    if normal_axis in ("+Y", "-Y"):
        sy = 1.0 if normal_axis == "+Y" else -1.0
        fy = cy + sy * (depth * 0.5)
        # Backing shadow plate
        m_iron.add_box((cx, cy + sy * 0.4, cz), (width - 1.6, 0.8, height - 1.6), units_per_tile=32.0)
        # Outer steel frame (top, bottom, left, right)
        m_steel.add_box((cx, fy, cz + height * 0.5 - frame_t * 0.5), (width, depth, frame_t), units_per_tile=48.0)
        m_steel.add_box((cx, fy, cz - height * 0.5 + frame_t * 0.5), (width, depth, frame_t), units_per_tile=48.0)
        m_steel.add_box((cx - width * 0.5 + frame_t * 0.5, fy, cz), (frame_t, depth, height), units_per_tile=48.0)
        m_steel.add_box((cx + width * 0.5 - frame_t * 0.5, fy, cz), (frame_t, depth, height), units_per_tile=48.0)
        # Slanted 3D louver slats
        inner_h = height - 2.0 * frame_t
        step = inner_h / slats
        for i in range(slats):
            sz = (cz - inner_h * 0.5) + step * (i + 0.5)
            m_steel.add_box(
                (cx, cy + sy * (depth * 0.55), sz),
                (width - 2.0 * frame_t + 0.4, 2.2, 0.9),
                rotation_deg=(-sy * 32.0, 0.0, 0.0),
                units_per_tile=48.0,
            )
    else:
        sx = 1.0 if normal_axis == "+X" else -1.0
        fx = cx + sx * (depth * 0.5)
        m_iron.add_box((cx + sx * 0.4, cy, cz), (0.8, width - 1.6, height - 1.6), units_per_tile=32.0)
        m_steel.add_box((fx, cy, cz + height * 0.5 - frame_t * 0.5), (depth, width, frame_t), units_per_tile=48.0)
        m_steel.add_box((fx, cy, cz - height * 0.5 + frame_t * 0.5), (depth, width, frame_t), units_per_tile=48.0)
        m_steel.add_box((fx, cy - width * 0.5 + frame_t * 0.5, cz), (depth, frame_t, height), units_per_tile=48.0)
        m_steel.add_box((fx, cy + width * 0.5 - frame_t * 0.5, cz), (depth, frame_t, height), units_per_tile=48.0)
        inner_h = height - 2.0 * frame_t
        step = inner_h / slats
        for i in range(slats):
            sz = (cz - inner_h * 0.5) + step * (i + 0.5)
            m_steel.add_box(
                (cx + sx * (depth * 0.55), cy, sz),
                (2.2, width - 2.0 * frame_t + 0.4, 0.9),
                rotation_deg=(0.0, sx * 32.0, 0.0),
                units_per_tile=48.0,
            )


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials ONLY (embedded_images == 0 in exported GLBs)
    mat_wood_body = prop_lib.make_vfs_material(
        "textures/wood/wood_m06a",
        fallback_srgb=(0.1479, 0.101, 0.0719),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    mat_wood_doors = prop_lib.make_vfs_material(
        "textures/wood/wood_c01",
        fallback_srgb=(0.22, 0.2109, 0.1958),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    mat_roof = prop_lib.make_vfs_material(
        "textures/miltary_wall/mroof_m01a",
        fallback_srgb=(0.1141, 0.1036, 0.1043),
        roughness=0.72,
        metallic=0.35,
        preview_manifest=preview_manifest,
    )
    mat_steel = prop_lib.make_vfs_material(
        "textures/factory_sd/metal_wall1",
        fallback_srgb=(0.157, 0.1573, 0.1757),
        roughness=0.64,
        metallic=0.45,
        preview_manifest=preview_manifest,
    )
    mat_iron = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.60,
        metallic=0.50,
        preview_manifest=preview_manifest,
    )

    acc_wood = MaterialMeshAccumulator("boxcar_wood_body", mat_wood_body)
    acc_doors = MaterialMeshAccumulator("boxcar_wood_doors", mat_wood_doors)
    acc_roof = MaterialMeshAccumulator("boxcar_roof", mat_roof)
    acc_steel = MaterialMeshAccumulator("boxcar_steel_frame", mat_steel)
    acc_iron = MaterialMeshAccumulator("boxcar_iron_hardware", mat_iron)

    # ------------------------------------------------------------------
    # 1. RIVETED STEEL CHASSIS UNDERFRAME (Z = 24.5 .. 36.0)
    # ------------------------------------------------------------------
    # Main floor deck / underbody belly plate
    acc_steel.add_box(
        center=(0.0, 0.0, 34.0),
        size=(BODY_LEN + 2.0, BODY_WIDTH + 1.0, 4.0),
        units_per_tile=96.0,
    )
    # Heavy outer longitudinal solebars (C-channels)
    for sy in (-1.0, 1.0):
        acc_steel.add_box(
            center=(0.0, sy * (BODY_HALF_Y - 1.5), 30.2),
            size=(BODY_LEN + 3.0, 4.2, 10.6),
            units_per_tile=96.0,
        )
        if not lod1:
            # Lower solebar flange lip
            acc_steel.add_box(
                center=(0.0, sy * (BODY_HALF_Y + 0.6), 25.4),
                size=(BODY_LEN + 2.0, 2.2, 1.6),
                units_per_tile=64.0,
            )
    # Headstocks (end buffer beams)
    for sx in (-1.0, 1.0):
        acc_steel.add_box(
            center=(sx * (HEADSTOCK_X - 1.2), 0.0, 31.2),
            size=(4.6, BODY_WIDTH + 4.0, 12.2),
            units_per_tile=64.0,
        )

    if not lod1:
        # Inner longitudinal steel center sills
        for sy in (-1.0, 1.0):
            acc_steel.add_box(
                center=(0.0, sy * 15.0, 29.5),
                size=(BODY_LEN - 4.0, 3.2, 8.5),
                units_per_tile=96.0,
            )
        # Transverse chassis cross-bearers
        for cx in (-145.0, -106.0, -56.0, 0.0, 56.0, 106.0, 145.0):
            acc_steel.add_box(
                center=(cx, 0.0, 29.8),
                size=(3.2, BODY_WIDTH - 4.0, 7.6),
                units_per_tile=64.0,
            )
        # Underfloor air-brake reservoir tank & brake truss rods
        acc_iron.add_cylinder(
            center=(22.0, 14.0, 22.8),
            radius=4.8,
            height=34.0,
            segments=8,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        acc_iron.add_box(
            center=(-24.0, -10.0, 23.2),
            size=(22.0, 12.0, 7.2),
            units_per_tile=48.0,
        )
        # Longitudinal brake pull rod connecting both axles
        acc_iron.add_box(
            center=(0.0, 0.0, 20.5),
            size=(AXLE_X * 2.0 - 16.0, 1.6, 1.6),
            units_per_tile=48.0,
        )
        # Under-door long boarding running board on both +/-Y sides with 3 sturdy hanger brackets
        for sy in (-1.0, 1.0):
            acc_wood.add_box(
                center=(0.0, sy * (BODY_HALF_Y + 3.2), 20.2),
                size=(78.0, 6.2, 2.0),
                uv_mode="box",
                units_per_tile=64.0,
            )
            for sx_b in (-30.0, 0.0, 30.0):
                acc_steel.add_box(
                    center=(sx_b, sy * (BODY_HALF_Y - 0.6), 23.2),
                    size=(2.4, 2.0, 7.2),
                    units_per_tile=48.0,
                )
                acc_steel.add_box(
                    center=(sx_b, sy * (BODY_HALF_Y + 2.4), 19.2),
                    size=(2.4, 7.2, 1.8),
                    units_per_tile=48.0,
                )

    # ------------------------------------------------------------------
    # 2. WHEELSETS, AXLE BOXES, LEAF SPRINGS & END BUFFERS/COUPLINGS
    # ------------------------------------------------------------------
    for sx in (-1.0, 1.0):
        build_wheel_assembly(acc_iron, acc_steel, sx * AXLE_X, lod1=lod1)
        build_end_buffers_and_couplings(acc_iron, acc_steel, sx, lod1=lod1)

    # ------------------------------------------------------------------
    # 3. VERTICAL-PLANKED WEATHERED WOODEN BOXCAR BODY (Z = 36 .. 132+)
    # ------------------------------------------------------------------
    # Build main timber body as an extruded barrel-topped prism matching the roof underside
    # so the wooden gable ends seamlessly fill the barrel arch with zero gaps!
    gable_segs = 6 if lod1 else 10
    body_profile: list[tuple[float, float]] = [
        (-BODY_HALF_Y, BODY_Z0),
        (BODY_HALF_Y, BODY_Z0),
    ]
    for i in range(gable_segs, -1, -1):
        frac = -1.0 + 2.0 * (i / gable_segs)
        y = frac * BODY_HALF_Y
        z = roof_z_at(y) - ROOF_THICK * 0.5
        body_profile.append((y, z))

    acc_wood.add_extruded_yz_profile(
        body_profile,
        -BODY_HALF_X,
        BODY_HALF_X,
        uv_mode="wood_vertical_m06a",
        units_per_tile=80.0,
    )

    # ------------------------------------------------------------------
    # 4. EXTERIOR STEEL FRAMING RIBS, DIAGONAL BRACES & CORNER GUSSETS
    # ------------------------------------------------------------------
    side_eave_z = roof_z_at(BODY_HALF_Y) - ROOF_THICK * 0.4  # ~136.0u
    wall_top_z = 132.0

    # Horizontal bottom belt rail & top eave header beam along both +/-Y sides
    for sy in (-1.0, 1.0):
        y_rail = sy * (BODY_HALF_Y + 0.9)
        acc_steel.add_box(
            center=(0.0, y_rail, BODY_Z0 + 1.8),
            size=(BODY_LEN + 3.2, 2.2, 3.8),
            units_per_tile=64.0,
        )
        acc_steel.add_box(
            center=(0.0, y_rail, wall_top_z - 1.2),
            size=(BODY_LEN + 3.2, 2.4, 3.4),
            units_per_tile=64.0,
        )

    # Corner vertical steel angle-posts (all 4 corners)
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            acc_steel.add_box(
                center=(sx * (BODY_HALF_X + 0.4), sy * (BODY_HALF_Y + 0.4), (BODY_Z0 + side_eave_z) * 0.5),
                size=(4.0, 4.0, side_eave_z - BODY_Z0),
                units_per_tile=64.0,
            )

    if not lod1:
        # Vertical side stanchion steel I/T-ribs along both +/-Y sides
        # Bays: outer vent bay (172..126), diagonal brace bay (126..82), flanking bay (82..42), door bay (-42..+42)
        side_post_xs = (-126.0, -82.0, -42.0, 42.0, 82.0, 126.0)
        for sy in (-1.0, 1.0):
            y_rib = sy * (BODY_HALF_Y + 1.1)
            for px in side_post_xs:
                acc_steel.add_box(
                    center=(px, y_rib, (BODY_Z0 + wall_top_z) * 0.5),
                    size=(3.2, 2.4, wall_top_z - BODY_Z0),
                    units_per_tile=64.0,
                )
            # Heavy diagonal steel framing braces (from bottom outer to top inner, matching reference.png)
            for sx in (-1.0, 1.0):
                acc_steel.add_strut(
                    (sx * 125.0, y_rib, BODY_Z0 + 3.0),
                    (sx * 83.0, y_rib, wall_top_z - 2.5),
                    width=3.2,
                    depth=2.2,
                    up_hint=(0.0, 1.0, 0.0),
                    units_per_tile=64.0,
                )
                # Corner riveted gusset plates (top & bottom of corner posts on side wall)
                acc_steel.add_box(
                    center=(sx * (BODY_HALF_X - 5.5), sy * (BODY_HALF_Y + 0.9), BODY_Z0 + 6.5),
                    size=(11.0, 1.8, 10.0),
                    units_per_tile=48.0,
                )
                acc_steel.add_box(
                    center=(sx * (BODY_HALF_X - 5.5), sy * (BODY_HALF_Y + 0.9), wall_top_z - 6.0),
                    size=(11.0, 1.8, 9.5),
                    units_per_tile=48.0,
                )

            # Upper louvered vents in outer side bays (X = +/-149, Z = 109..126)
            for sx in (-1.0, 1.0):
                build_louver_vent(
                    acc_steel,
                    acc_iron,
                    center=(sx * 149.0, sy * BODY_HALF_Y, 117.0),
                    width=30.0,
                    height=17.0,
                    normal_axis="+Y" if sy > 0 else "-Y",
                    slats=5,
                )
                # Small cargo stencil/chalkboard plate at lower outer bay
                acc_iron.add_box(
                    center=(sx * 149.0, sy * (BODY_HALF_Y + 0.8), 52.0),
                    size=(14.0, 1.4, 11.0),
                    units_per_tile=32.0,
                )

            # Vertical corner iron grab rungs on side walls near ends
            for sx in (-1.0, 1.0):
                gx = sx * (BODY_HALF_X - 4.0)
                gy = sy * (BODY_HALF_Y + 3.4)
                acc_iron.add_box((gx, gy, 62.0), (1.3, 1.3, 34.0), units_per_tile=32.0)
                for gz in (45.5, 78.5):
                    acc_iron.add_box((gx, sy * (BODY_HALF_Y + 1.8), gz), (1.3, 3.4, 1.3), units_per_tile=32.0)

        # End wall framing (+/-X ends): 2 tall vertical steel stanchions + horizontal belt + upper vent + grab rungs
        for sx in (-1.0, 1.0):
            x_end = sx * (BODY_HALF_X + 1.0)
            # Bottom horizontal end rail
            acc_steel.add_box(
                center=(x_end, 0.0, BODY_Z0 + 1.8),
                size=(2.2, BODY_WIDTH + 3.2, 3.8),
                units_per_tile=64.0,
            )
            # Upper cross-header rail
            acc_steel.add_box(
                center=(x_end, 0.0, wall_top_z - 2.0),
                size=(2.0, BODY_WIDTH + 2.0, 3.0),
                units_per_tile=64.0,
            )
            # Two heavy vertical steel end stanchions running all the way up to the barrel arch
            for sy in (-1.0, 1.0):
                py = sy * 17.5
                top_z = roof_z_at(py) - ROOF_THICK * 0.5
                acc_steel.add_box(
                    center=(x_end, py, (BODY_Z0 + top_z) * 0.5),
                    size=(2.6, 3.6, top_z - BODY_Z0),
                    units_per_tile=64.0,
                )
                # End corner gusset plates
                acc_steel.add_box(
                    center=(sx * (BODY_HALF_X + 0.8), sy * (BODY_HALF_Y - 5.5), BODY_Z0 + 6.5),
                    size=(1.8, 11.0, 10.0),
                    units_per_tile=48.0,
                )
                acc_steel.add_box(
                    center=(sx * (BODY_HALF_X + 0.8), sy * (BODY_HALF_Y - 5.5), wall_top_z - 5.5),
                    size=(1.8, 11.0, 9.0),
                    units_per_tile=48.0,
                )
                # End vertical grab rungs near corners
                gy = sy * (BODY_HALF_Y - 3.5)
                gx = sx * (BODY_HALF_X + 3.2)
                acc_iron.add_box((gx, gy, 62.0), (1.3, 1.3, 34.0), units_per_tile=32.0)
                for gz in (45.5, 78.5):
                    acc_iron.add_box((sx * (BODY_HALF_X + 1.6), gy, gz), (3.4, 1.3, 1.3), units_per_tile=32.0)

            # Upper center gable louvered vent
            build_louver_vent(
                acc_steel,
                acc_iron,
                center=(sx * BODY_HALF_X, 0.0, 134.5),
                width=22.0,
                height=14.0,
                normal_axis="+X" if sx > 0 else "-X",
                slats=4,
            )

    # ------------------------------------------------------------------
    # 5. RECESSED SLIDING CENTER FREIGHT DOORS & OVERHEAD DOOR TRACKS
    # ------------------------------------------------------------------
    door_w = 80.0       # X: -40 .. +40
    door_z0 = 40.0
    door_z1 = 125.0
    door_h = door_z1 - door_z0
    door_zc = (door_z0 + door_z1) * 0.5

    for sy in (-1.0, 1.0):
        # Overhead steel sliding door track rail (extends asymmetrically along slide runway)
        track_x0 = -45.0 if sy > 0 else -124.0
        track_x1 = 124.0 if sy > 0 else 45.0
        track_cx = (track_x0 + track_x1) * 0.5
        track_len = track_x1 - track_x0
        acc_steel.add_box(
            center=(track_cx, sy * (BODY_HALF_Y + 3.2), 127.6),
            size=(track_len, 3.2, 3.2),
            units_per_tile=64.0,
        )
        # Bottom door guide rail
        acc_steel.add_box(
            center=(track_cx, sy * (BODY_HALF_Y + 2.4), 38.6),
            size=(track_len, 2.6, 2.2),
            units_per_tile=64.0,
        )

        # Sliding wooden freight door panel (distinct vertical wood_c01 texture!)
        acc_doors.add_box(
            center=(0.0, sy * (BODY_HALF_Y + 1.4), door_zc),
            size=(door_w - 4.0, 2.4, door_h - 4.0),
            uv_mode="door_fit_c01",
            uv_bounds=(-door_w * 0.5, door_w * 0.5, door_z0, door_z1),
        )

        # Steel perimeter frame around sliding door (creates crisp 3D recessed door look!)
        frame_y = sy * (BODY_HALF_Y + 2.2)
        ft = 3.8
        acc_steel.add_box((0.0, frame_y, door_z1 - ft * 0.5), (door_w, 2.6, ft), units_per_tile=48.0)
        acc_steel.add_box((0.0, frame_y, door_z0 + ft * 0.5), (door_w, 2.6, ft), units_per_tile=48.0)
        for sx_d in (-1.0, 1.0):
            acc_steel.add_box(
                (sx_d * (door_w * 0.5 - ft * 0.5), frame_y, door_zc),
                (ft, 2.6, door_h),
                units_per_tile=48.0,
            )
        # Center vertical steel stile dividing the sliding door into two recessed plank bays
        acc_steel.add_box(
            (0.0, frame_y, door_zc),
            (3.4, 2.4, door_h - ft),
            units_per_tile=48.0,
        )

        if not lod1:
            # 4 corner steel gusset plates on sliding door
            for sx_d in (-1.0, 1.0):
                for sz_d in (door_z0 + 6.5, door_z1 - 6.5):
                    acc_steel.add_box(
                        (sx_d * (door_w * 0.5 - 6.0), sy * (BODY_HALF_Y + 2.6), sz_d),
                        (10.0, 1.6, 9.0),
                        units_per_tile=48.0,
                    )
            # Overhead hanger roller brackets connecting top of sliding door to rail
            for rx in (-28.0, 28.0):
                acc_iron.add_box(
                    (rx, sy * (BODY_HALF_Y + 3.4), 125.5),
                    (5.0, 2.4, 6.2),
                    units_per_tile=32.0,
                )
            # Door latch lock box + curved iron handle on leading edge
            latch_x = -36.5 if sy > 0 else 36.5
            acc_iron.add_box(
                (latch_x, sy * (BODY_HALF_Y + 3.6), 66.0),
                (8.5, 2.2, 5.5),
                units_per_tile=32.0,
            )
            acc_iron.add_box(
                (latch_x + (3.2 if sy > 0 else -3.2), sy * (BODY_HALF_Y + 4.8), 61.5),
                (1.6, 1.8, 10.5),
                units_per_tile=32.0,
            )

    # ------------------------------------------------------------------
    # 6. BARREL-ARCHED WEATHERED CORRUGATED METAL ROOF (Z = 132 .. 148)
    # ------------------------------------------------------------------
    roof_segs = 8 if lod1 else 12
    acc_roof.add_arch_shell(
        x0=-ROOF_HALF_X,
        x1=ROOF_HALF_X,
        half_y=56.0 if lod1 else ROOF_HALF_Y,
        z_offset=0.45 if lod1 else 0.0,
        thickness=ROOF_THICK,
        segments=roof_segs,
        uv_mode="roof_arch",
        units_per_tile=96.0,
    )

    if not lod1:
        # Raised curved steel standing-seam ribs along the barrel roof + gable fascia trims
        seam_xs = (-176.7, -118.0, -59.0, 0.0, 59.0, 118.0, 176.7)
        for sx_r in seam_xs:
            is_end = abs(sx_r) > 170.0
            rib_w = 2.6 if is_end else 1.4
            rib_h = 1.6 if is_end else 0.9
            acc_steel.add_arch_shell(
                x0=sx_r - rib_w * 0.5,
                x1=sx_r + rib_w * 0.5,
                half_y=ROOF_HALF_Y + (0.2 if is_end else -0.3),
                z_offset=0.45,
                thickness=ROOF_THICK + rib_h if is_end else rib_h,
                segments=10,
                uv_mode="box",
                units_per_tile=64.0,
            )
        # Longitudinal eave drip-edge steel rain gutters on both +/-Y roof edges (exact +/-56.0u)
        for sy in (-1.0, 1.0):
            acc_steel.add_box(
                center=(0.0, sy * 55.0, ROOF_EAVE_Z - 1.0),
                size=(ROOF_HALF_X * 2.0, 2.0, 2.4),
                units_per_tile=64.0,
            )
    else:
        # Simplified side vertical stanchions, diagonal braces, and end stanchions on LOD1
        # for seamless LOD0->LOD1 silhouette transition (~20-25% of LOD0 triangles)
        for sy in (-1.0, 1.0):
            y_rib = sy * (BODY_HALF_Y + 1.0)
            for px in (-126.0, -82.0, -42.0, 42.0, 82.0, 126.0):
                acc_steel.add_box(
                    center=(px, y_rib, (BODY_Z0 + wall_top_z) * 0.5),
                    size=(3.2, 2.2, wall_top_z - BODY_Z0),
                    units_per_tile=64.0,
                )
            for sx in (-1.0, 1.0):
                acc_steel.add_strut(
                    (sx * 125.0, y_rib, BODY_Z0 + 3.0),
                    (sx * 83.0, y_rib, wall_top_z - 2.5),
                    width=3.2,
                    depth=2.0,
                    up_hint=(0.0, 1.0, 0.0),
                    units_per_tile=64.0,
                )
        for sx in (-1.0, 1.0):
            x_end = sx * (BODY_HALF_X + 1.0)
            for sy in (-1.0, 1.0):
                py = sy * 17.5
                top_z = roof_z_at(py) - ROOF_THICK * 0.5
                acc_steel.add_box(
                    center=(x_end, py, (BODY_Z0 + top_z) * 0.5),
                    size=(2.4, 3.4, top_z - BODY_Z0),
                    units_per_tile=64.0,
                )

    # Finalize the 5 batched render objects (only 5 render primitives total!)
    for acc in (acc_wood, acc_doors, acc_roof, acc_steel, acc_iron):
        if len(acc.bm.faces) > 0:
            acc.finalize()
        else:
            acc.bm.free()

    # ------------------------------------------------------------------
    # 7. CONVEX COLLISION HULLS (LOD0 ONLY — ZERO col_* IN LOD1)
    # ------------------------------------------------------------------
    if not lod1:
        # Solid steel chassis underframe deck (Z = 24..36)
        prop_lib.add_col_box(
            "underframe",
            center=(0.0, 0.0, 30.0),
            size=(BODY_LEN + 4.0, BODY_WIDTH, 12.0),
            surface="metal",
        )
        # Front & rear wheelset blocks touching Z = 0 (non-overlapping below underframe) are
        # movement-only clip: shots and line of sight pass under the car between the wheels.
        # The wheels, axle shafts and journal boxes themselves stay solid.
        for label, ax in (("axle_front", AXLE_X), ("axle_rear", -AXLE_X)):
            prop_lib.add_col_box(
                label,
                center=(ax, 0.0, 12.0),
                size=(32.0, 76.0, 24.0),
                surface="metal",
                clip=True,
            )
            prop_lib.add_col_box(
                f"{label}_shaft",
                center=(ax, 0.0, WHEEL_CENTER_Z),
                size=(5.4, 74.0, 5.4),
                surface="metal",
            )
            for side, sy in (("l", 1.0), ("r", -1.0)):
                # Flanged wheel: flange (r 15, inner face) + tread (r 14) as one 12-sided hull
                wheel_pts = []
                for r, y in (
                    (WHEEL_FLANGE_R, sy * (WHEEL_GAUGE_Y - 2.8)),
                    (WHEEL_FLANGE_R, sy * (WHEEL_GAUGE_Y - 1.6)),
                    (WHEEL_TREAD_R, sy * (WHEEL_GAUGE_Y + 2.2)),
                ):
                    for k in range(12):
                        a = k * math.tau / 12.0
                        wheel_pts.append(
                            (ax + r * math.cos(a), y, WHEEL_CENTER_Z + r * math.sin(a))
                        )
                prop_lib.add_col_hull(f"{label}_wheel_{side}", wheel_pts, surface="metal")
                # Journal box + front cover outside the wheel
                prop_lib.add_col_box(
                    f"{label}_journal_{side}",
                    center=(ax, sy * 36.0, WHEEL_CENTER_Z),
                    size=(9.0, 9.0, 9.6),
                    surface="metal",
                )
        # Main enclosed wooden boxcar body (Z = 36..132, includes sliding door projection)
        prop_lib.add_col_box(
            "body",
            center=(0.0, 0.0, (BODY_Z0 + BODY_Z1) * 0.5),
            size=(BODY_LEN, BODY_WIDTH + 8.0, BODY_Z1 - BODY_Z0),
            surface="wood",
        )
        # Walkable convex barrel-arched roof prism (14 unique verts <= 64 cap, Z = 132..148)
        roof_col_pts: list[tuple[float, float, float]] = []
        col_ys = (-56.0, -38.0, -19.0, 0.0, 19.0, 38.0, 56.0)
        for rx in (-ROOF_HALF_X, ROOF_HALF_X):
            roof_col_pts.append((rx, -56.0, BODY_Z1))
            roof_col_pts.append((rx, 56.0, BODY_Z1))
            for ry in col_ys:
                roof_col_pts.append((rx, ry, max(BODY_Z1 + 1.5, roof_z_at(ry) + 0.45)))
        prop_lib.add_col_hull("top", roof_col_pts, surface="roof")

        # Four corner steel buffer blocks (non-overlapping beyond +/-174u to +/-192u)
        buffer_labels = [
            ("buffers_fl", 1.0, 1.0),
            ("buffers_fr", 1.0, -1.0),
            ("buffers_rl", -1.0, 1.0),
            ("buffers_rr", -1.0, -1.0),
        ]
        for label, sx, sy in buffer_labels:
            prop_lib.add_col_box(
                label,
                center=(sx * 183.0, sy * BUFFER_Y, BUFFER_Z),
                size=(18.0, 14.0, 14.0),
                surface="metal",
            )


def main() -> None:
    args = parse_args()
    preview_manifest = prop_lib.load_preview_manifest(args.preview_manifest)

    # Build LOD0, render 2x2 verification sheet with preview textures attached, then export stripped GLB
    build_geometry(preview_manifest, lod1=False)
    if not args.skip_preview:
        prop_lib.render_preview_sheet(PROP_DIR / "preview.png", panel_size=384, samples=16)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}.glb", include_collision=True)

    # Build and export simplified LOD1 (zero col_* nodes)
    build_geometry(preview_manifest, lod1=True)
    prop_lib.export_glb(PROP_DIR / f"{PROP_NAME}_lod1.glb", include_collision=False)


if __name__ == "__main__":
    main()
