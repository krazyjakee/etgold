#!/usr/bin/env python3
"""Procedural Blender Python build script for Iron Valley prop: rail_flatcar.

WWII European two-axle timber-deck flatbed railcar (Flachwagen) authored in
id Tech 3 Z-up coordinates (32 units = 1 m, ground origin at Z = 0, forward +X).

Target dimensions: 360 x 112 x 48u
- X: -180..+180 (324u deck/frame body + 18u spring buffers at each end)
- Y: -56..+56 (104u plank deck, 107u rub-rails, 112u outer stake pockets)
- Z: 0..48 (wheels touch Z=0, steel frame Z=24..36, timber deck Z=36..42, end curbs Z=42..48)

Usage:
    blender --background --python maps/iron_valley/props/rail_flatcar/build.py -- \
      --preview-manifest /tmp/etgold-prop-cache/rail_flatcar/textures.json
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


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest", help="JSON manifest from et_textures.py extract")
    p.add_argument("--skip-preview", action="store_true")
    return p.parse_args(argv)


class MaterialMeshBuilder:
    """Accumulates geometry + clean UVs into a single BMesh per material for low draw-call count."""

    def __init__(self, name: str, material: bpy.types.Material) -> None:
        self.name = name
        self.material = material
        self.bm = bmesh.new()
        self.uv_layer = self.bm.loops.layers.uv.verify()

    def _apply_uvs(
        self,
        faces: list[bmesh.types.BMFace],
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        swap_xy_on_z: bool = False,
        scale_u: float = 1.0,
        scale_v: float = 1.0,
    ) -> None:
        inv = 1.0 / max(1e-4, float(units_per_tile))
        ou, ov = uv_offset
        for face in faces:
            n = face.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            for loop in face.loops:
                co = loop.vert.co
                if az >= ax and az >= ay:
                    if swap_xy_on_z:
                        u, v = co.y * inv * scale_u + ou, co.x * inv * scale_v + ov
                    else:
                        u, v = co.x * inv * scale_u + ou, co.y * inv * scale_v + ov
                elif ax >= ay:
                    u, v = co.y * inv * scale_u + ou, co.z * inv * scale_v + ov
                else:
                    u, v = co.x * inv * scale_u + ou, co.z * inv * scale_v + ov
                loop[self.uv_layer].uv = (u, v)

    def _merge_sub_bm(
        self,
        sub: bmesh.BMesh,
        *,
        units_per_tile: float = 128.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        swap_xy_on_z: bool = False,
        scale_u: float = 1.0,
        scale_v: float = 1.0,
    ) -> None:
        bmesh.ops.recalc_face_normals(sub, faces=sub.faces)
        sub_uv = sub.loops.layers.uv.verify()
        inv = 1.0 / max(1e-4, float(units_per_tile))
        ou, ov = uv_offset
        for face in sub.faces:
            n = face.normal
            ax, ay, az = abs(n.x), abs(n.y), abs(n.z)
            for loop in face.loops:
                co = loop.vert.co
                if az >= ax and az >= ay:
                    if swap_xy_on_z:
                        u, v = co.y * inv * scale_u + ou, co.x * inv * scale_v + ov
                    else:
                        u, v = co.x * inv * scale_u + ou, co.y * inv * scale_v + ov
                elif ax >= ay:
                    u, v = co.y * inv * scale_u + ou, co.z * inv * scale_v + ov
                else:
                    u, v = co.x * inv * scale_u + ou, co.z * inv * scale_v + ov
                loop[sub_uv].uv = (u, v)

        # Copy sub BMesh vertices/faces/UVs into accumulator BMesh
        vert_map: dict[int, bmesh.types.BMVert] = {}
        sub.verts.index_update()
        for v in sub.verts:
            vert_map[v.index] = self.bm.verts.new(v.co)
        for face in sub.faces:
            new_verts = [vert_map[v.index] for v in face.verts]
            try:
                nf = self.bm.faces.new(new_verts)
            except ValueError:
                continue
            nf.smooth = face.smooth
            for src_loop, dst_loop in zip(face.loops, nf.loops):
                dst_loop[self.uv_layer].uv = src_loop[sub_uv].uv
        sub.free()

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
        swap_xy_on_z: bool = False,
        scale_u: float = 1.0,
        scale_v: float = 1.0,
    ) -> None:
        sub = bmesh.new()
        bmesh.ops.create_cube(sub, size=1.0)
        bmesh.ops.transform(
            sub,
            matrix=Matrix.Diagonal((float(size[0]), float(size[1]), float(size[2]), 1.0)),
            verts=sub.verts,
        )
        if bevel_width > 0.0:
            bmesh.ops.bevel(
                sub,
                geom=list(sub.edges),
                offset=float(bevel_width),
                segments=int(bevel_segments),
                affect="EDGES",
                clamp_overlap=True,
            )
        rot_mat = Euler([math.radians(a) for a in rotation_deg], "XYZ").to_matrix().to_4x4()
        trans_mat = Matrix.Translation(Vector(center))
        bmesh.ops.transform(sub, matrix=trans_mat @ rot_mat, verts=sub.verts)
        self._merge_sub_bm(
            sub,
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
            swap_xy_on_z=swap_xy_on_z,
            scale_u=scale_u,
            scale_v=scale_v,
        )

    def add_cylinder(
        self,
        center: Sequence[float],
        radius: float,
        height: float,
        *,
        radius_top: float | None = None,
        segments: int = 12,
        rotation_deg: Sequence[float] = (0.0, 0.0, 0.0),
        units_per_tile: float = 64.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
        smooth: bool = False,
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
        if smooth:
            for f in sub.faces:
                f.smooth = True
        self._merge_sub_bm(sub, units_per_tile=units_per_tile, uv_offset=uv_offset)

    def add_ring_annulus(
        self,
        center: Sequence[float],
        inner_radius: float,
        outer_radius: float,
        thickness: float,
        *,
        axis: str = "Y",
        segments: int = 16,
        units_per_tile: float = 64.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
    ) -> None:
        """Create a hollow annular ring (e.g., wheel tread rim or flange) centered along axis."""
        sub = bmesh.new()
        half_t = thickness * 0.5
        rings = []
        for s_t in (-half_t, half_t):
            in_ring = []
            out_ring = []
            for i in range(segments):
                ang = (2.0 * math.pi * i) / segments
                ca, sa = math.cos(ang), math.sin(ang)
                if axis == "Y":
                    p_in = (ca * inner_radius, s_t, sa * inner_radius)
                    p_out = (ca * outer_radius, s_t, sa * outer_radius)
                elif axis == "X":
                    p_in = (s_t, ca * inner_radius, sa * inner_radius)
                    p_out = (s_t, ca * outer_radius, sa * outer_radius)
                else:
                    p_in = (ca * inner_radius, sa * inner_radius, s_t)
                    p_out = (ca * outer_radius, sa * outer_radius, s_t)
                in_ring.append(sub.verts.new(p_in))
                out_ring.append(sub.verts.new(p_out))
            rings.append((in_ring, out_ring))

        in0, out0 = rings[0]
        in1, out1 = rings[1]
        for i in range(segments):
            j = (i + 1) % segments
            # Side faces (-half_t and +half_t)
            sub.faces.new((in0[i], out0[i], out0[j], in0[j]))
            sub.faces.new((in1[j], out1[j], out1[i], in1[i]))
            # Outer cylindrical rim
            sub.faces.new((out0[i], out1[i], out1[j], out0[j]))
            # Inner cylindrical rim
            sub.faces.new((in0[j], in1[j], in1[i], in0[i]))

        bmesh.ops.transform(sub, matrix=Matrix.Translation(Vector(center)), verts=sub.verts)
        self._merge_sub_bm(sub, units_per_tile=units_per_tile, uv_offset=uv_offset)

    def add_prism_extrude_y(
        self,
        pts_xz: Sequence[tuple[float, float]],
        y_center: float,
        thickness_y: float,
        *,
        units_per_tile: float = 96.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
    ) -> None:
        """Create a closed polygonal prism from a 2D (X, Z) profile extruded along Y."""
        sub = bmesh.new()
        y0 = y_center - thickness_y * 0.5
        y1 = y_center + thickness_y * 0.5
        v0 = [sub.verts.new((float(x), y0, float(z))) for (x, z) in pts_xz]
        v1 = [sub.verts.new((float(x), y1, float(z))) for (x, z) in pts_xz]
        sub.faces.new(v0)
        sub.faces.new(list(reversed(v1)))
        n = len(pts_xz)
        for i in range(n):
            j = (i + 1) % n
            sub.faces.new((v0[i], v0[j], v1[j], v1[i]))
        self._merge_sub_bm(sub, units_per_tile=units_per_tile, uv_offset=uv_offset)

    def add_beam_between(
        self,
        p0: Sequence[float],
        p1: Sequence[float],
        width: float,
        height: float,
        *,
        units_per_tile: float = 96.0,
        uv_offset: tuple[float, float] = (0.0, 0.0),
    ) -> None:
        """Create a rectangular strut connecting p0 to p1 in the X-Z plane (width along Y)."""
        v0 = Vector(p0)
        v1 = Vector(p1)
        delta = v1 - v0
        length = delta.length
        if length < 1e-3:
            return
        mid = (v0 + v1) * 0.5
        angle_y = -math.degrees(math.atan2(delta.z, delta.x))
        self.add_box(
            center=mid,
            size=(length, width, height),
            rotation_deg=(0.0, angle_y, 0.0),
            units_per_tile=units_per_tile,
            uv_offset=uv_offset,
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


def build_wheelset_lod0(
    iron: MaterialMeshBuilder,
    steel: MaterialMeshBuilder,
    axle_x: float,
) -> None:
    """Build one complete European railcar axle with 2 flanged spoked wheels, axle boxes,
    W-iron axle guards, and multi-leaf elliptical springs."""
    wheel_z = 15.0  # Ø30u wheel flange touches Z = 0.0 exactly
    wheel_y_abs = 30.0  # 60u gauge center-to-center

    # Forged steel axle shaft extending into outer axle boxes
    iron.add_cylinder(
        center=(axle_x, 0.0, wheel_z),
        radius=2.5,
        height=92.0,
        segments=10,
        rotation_deg=(90.0, 0.0, 0.0),
        units_per_tile=48.0,
    )

    for sy in (-1.0, 1.0):
        wy = sy * wheel_y_abs
        # Outer tread rim (radius 10.6..14.0, width 4.8u; segments=12 divisible by 4 -> exact Z=0 contact)
        iron.add_ring_annulus(
            center=(axle_x, wy, wheel_z),
            inner_radius=10.6,
            outer_radius=14.0,
            thickness=4.8,
            axis="Y",
            segments=12,
            units_per_tile=48.0,
        )
        # Inner wheel flange (radius 13.2..15.0, width 1.6u on track-interior side -> bottom at Z=0.0!)
        flange_y = wy - sy * 2.1
        iron.add_ring_annulus(
            center=(axle_x, flange_y, wheel_z),
            inner_radius=13.2,
            outer_radius=15.0,
            thickness=1.6,
            axis="Y",
            segments=12,
            units_per_tile=48.0,
        )
        # Recessed wheel web disc (gives solid shadow behind spokes so it never looks hollow from angles)
        steel.add_cylinder(
            center=(axle_x, wy, wheel_z),
            radius=11.0,
            height=1.2,
            segments=12,
            rotation_deg=(90.0, 0.0, 0.0),
            units_per_tile=64.0,
        )
        # Central cast-iron hub boss
        iron.add_cylinder(
            center=(axle_x, wy, wheel_z),
            radius=4.2,
            height=5.6,
            segments=10,
            rotation_deg=(90.0, 0.0, 0.0),
            units_per_tile=48.0,
        )
        # 8 heavy radial spokes (matching reference.png spoked cast-steel wheel silhouette)
        for k in range(8):
            ang = k * (math.pi / 4.0)
            mid_r = 7.4
            sx = axle_x + math.cos(ang) * mid_r
            sz = wheel_z + math.sin(ang) * mid_r
            iron.add_box(
                center=(sx, wy, sz),
                size=(7.0, 2.6, 1.6),
                rotation_deg=(0.0, -math.degrees(ang), 0.0),
                units_per_tile=48.0,
            )

        # Journal / Axle box outside the wheel (under the side-sill at Y = ±45.5)
        box_y = sy * 45.5
        iron.add_box(
            center=(axle_x, box_y, wheel_z),
            size=(11.0, 7.2, 9.2),
            units_per_tile=48.0,
        )
        # Circular journal cover cap on outer face
        iron.add_cylinder(
            center=(axle_x, box_y + sy * 4.0, wheel_z),
            radius=3.4,
            height=1.8,
            segments=8,
            rotation_deg=(90.0, 0.0, 0.0),
            units_per_tile=32.0,
        )
        # Axle-box mounting cheek bolts
        for dx in (-3.6, 3.6):
            iron.add_box(
                center=(axle_x + dx, box_y + sy * 3.8, wheel_z + 2.8),
                size=(1.4, 1.2, 1.4),
                units_per_tile=32.0,
            )

        # W-iron axle guard (Achshalter) bolted to underside of side-sill
        guard_y = sy * 45.5
        # Left and right diagonal legs sloping from side-sill (Z=24.2) down to axle box sides
        for dx in (-1.0, 1.0):
            iron.add_beam_between(
                (axle_x + dx * 21.5, guard_y, 24.4),
                (axle_x + dx * 7.8, guard_y, 13.0),
                width=2.2,
                height=3.2,
                units_per_tile=48.0,
            )
            # Vertical axle-box hornblock guide
            iron.add_box(
                center=(axle_x + dx * 6.4, guard_y, 17.5),
                size=(2.4, 2.8, 13.0),
                units_per_tile=48.0,
            )
        # Bottom hornblock tie strap under the axle box
        iron.add_box(
            center=(axle_x, guard_y, 10.2),
            size=(17.0, 2.4, 1.6),
            units_per_tile=48.0,
        )

        # Multi-leaf elliptical spring pack resting on axle box (Z=19.8..24.2)
        leaf_specs = [
            (38.0, 23.4, 1.3),
            (30.0, 22.1, 1.3),
            (22.0, 20.8, 1.3),
            (14.0, 19.6, 1.1),
        ]
        for l_len, l_z, l_h in leaf_specs:
            iron.add_box(
                center=(axle_x, guard_y + sy * 1.4, l_z),
                size=(l_len, 3.2, l_h),
                units_per_tile=48.0,
            )
        # Central spring buckle clamp
        iron.add_box(
            center=(axle_x, guard_y + sy * 1.4, 21.7),
            size=(4.6, 4.2, 5.2),
            units_per_tile=32.0,
        )
        # Spring end shackle brackets hanging from side-sill
        for dx in (-19.0, 19.0):
            iron.add_box(
                center=(axle_x + dx, guard_y + sy * 1.2, 24.1),
                size=(3.4, 4.0, 3.0),
                units_per_tile=32.0,
            )

        # Brake shoe hugging wheel inner side
        iron.add_box(
            center=(axle_x - math.copysign(14.4, axle_x), wy, wheel_z - 1.5),
            size=(2.6, 4.2, 7.5),
            rotation_deg=(0.0, math.copysign(12.0, axle_x), 0.0),
            units_per_tile=48.0,
        )


def build_end_gear_lod0(
    iron: MaterialMeshBuilder,
    steel: MaterialMeshBuilder,
    end_sign: float,
) -> None:
    """Build twin European spring buffers, central screw-coupling hook & dangling link,
    and corner shunter footsteps at X = end_sign * 162..180."""
    headstock_x = end_sign * 162.0
    buf_z = 32.5

    # Twin round spring buffers (outer buffer face reaches X = ±180.0 exact!)
    for sy in (-1.0, 1.0):
        by = sy * 32.0
        # Square bolted base flange on headstock
        iron.add_box(
            center=(headstock_x + end_sign * 0.9, by, buf_z),
            size=(1.8, 12.6, 11.4),
            units_per_tile=48.0,
        )
        # Tapered cast-iron buffer housing sleeve
        iron.add_cylinder(
            center=(headstock_x + end_sign * 5.6, by, buf_z),
            radius=4.4 if end_sign > 0 else 3.4,
            radius_top=3.4 if end_sign > 0 else 4.4,
            height=8.0,
            segments=10,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        # Steel plunger shank
        iron.add_cylinder(
            center=(headstock_x + end_sign * 12.8, by, buf_z),
            radius=2.5,
            height=7.0,
            segments=8,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        # Round buffer head face plate (X extends to ±180.0)
        iron.add_cylinder(
            center=(headstock_x + end_sign * 17.0, by, buf_z),
            radius=6.2,
            radius_top=5.8 if end_sign > 0 else 6.2,
            height=2.0,
            segments=12,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=48.0,
        )
        # Corner shunter footstep tucked below buffer outer side
        step_x = end_sign * 149.0
        step_y = sy * 44.5
        iron.add_box(
            center=(step_x, step_y, 16.0),
            size=(10.0, 5.0, 1.4),
            units_per_tile=48.0,
        )
        for dx in (-4.2, 4.2):
            iron.add_box(
                center=(step_x + dx, step_y - sy * 1.4, 20.4),
                size=(1.4, 1.6, 8.8),
                units_per_tile=48.0,
            )

    # Central drawbar mounting plate
    iron.add_box(
        center=(headstock_x + end_sign * 0.9, 0.0, buf_z - 0.5),
        size=(1.8, 13.0, 10.5),
        units_per_tile=48.0,
    )
    # Forged steel coupling hook (3-segment curved profile)
    iron.add_box(
        center=(headstock_x + end_sign * 4.5, 0.0, buf_z - 1.2),
        size=(6.2, 2.8, 3.0),
        units_per_tile=32.0,
    )
    iron.add_box(
        center=(headstock_x + end_sign * 7.8, 0.0, buf_z + 0.4),
        size=(2.6, 2.6, 5.2),
        rotation_deg=(0.0, end_sign * -24.0, 0.0),
        units_per_tile=32.0,
    )
    # Hanging screw-coupler shackle & oval chain link (seen prominently in front & side views)
    link_x = headstock_x + end_sign * 4.8
    # Upper clevis loop
    for dy in (-2.0, 2.0):
        iron.add_box(
            center=(link_x, dy, buf_z - 5.5),
            size=(1.5, 1.4, 7.6),
            units_per_tile=32.0,
        )
    iron.add_box(
        center=(link_x, 0.0, buf_z - 9.2),
        size=(1.8, 5.4, 1.6),
        units_per_tile=32.0,
    )
    # Lower hanging chain link
    for dy in (-2.2, 2.2):
        iron.add_box(
            center=(link_x, dy, buf_z - 13.5),
            size=(1.4, 1.3, 7.8),
            units_per_tile=32.0,
        )
    iron.add_box(
        center=(link_x, 0.0, buf_z - 17.2),
        size=(1.6, 5.6, 1.5),
        units_per_tile=32.0,
    )


def build_geometry(preview_manifest: dict[str, dict], *, lod1: bool = False) -> None:
    prop_lib.reset_scene()

    # Stock/HD VFS-referenced materials ONLY (zero embedded images in committed GLBs)
    m_wood = prop_lib.make_vfs_material(
        "textures/wood/wood_m02",
        fallback_srgb=(0.1927, 0.1549, 0.1237),
        roughness=0.88,
        metallic=0.0,
        preview_manifest=preview_manifest,
    )
    m_steel = prop_lib.make_vfs_material(
        "textures/factory_sd/metal_wall1",
        fallback_srgb=(0.1570, 0.1573, 0.1757),
        roughness=0.58,
        metallic=0.62,
        preview_manifest=preview_manifest,
    )
    m_iron = prop_lib.make_vfs_material(
        "textures/metals_sd/detail_b",
        fallback_srgb=(0.1316, 0.1345, 0.1054),
        roughness=0.50,
        metallic=0.78,
        preview_manifest=preview_manifest,
    )

    wood = MaterialMeshBuilder("flatcar_wood_deck", m_wood)
    steel = MaterialMeshBuilder("flatcar_steel_frame", m_steel)
    iron = MaterialMeshBuilder("flatcar_iron_hardware", m_iron)

    if not lod1:
        # =====================================================================
        # LOD0: Full WWII European Flachwagen Flatbed Railcar (360 x 112 x 48u)
        # =====================================================================

        # 1. HEAVY RIVETED STEEL SIDE-SILL FRAME & UNDERFRAME (Z = 24..36u)
        for sy in (-1.0, 1.0):
            # Side-sill C-channel: recessed web + crisp top & bottom flanges
            steel.add_box(
                center=(0.0, sy * 47.4, 30.0),
                size=(324.0, 2.8, 9.2),
                units_per_tile=128.0,
            )
            steel.add_box(
                center=(0.0, sy * 48.2, 35.2),
                size=(324.0, 5.6, 1.6),
                units_per_tile=128.0,
            )
            steel.add_box(
                center=(0.0, sy * 48.2, 24.8),
                size=(324.0, 5.6, 1.6),
                units_per_tile=128.0,
            )
            # Web stiffener gussets along the C-channel interior bay
            for gx in (-140.0, -104.0, -56.0, 0.0, 56.0, 104.0, 140.0):
                iron.add_box(
                    center=(gx, sy * 49.4, 30.0),
                    size=(2.4, 2.2, 9.0),
                    units_per_tile=64.0,
                )

            # Underframe center truss rod & queen-post bracing between axles (Z = 14.5..24.2)
            truss_y = sy * 42.0
            steel.add_beam_between((-76.0, truss_y, 24.2), (-40.0, truss_y, 15.0), width=2.4, height=2.6)
            steel.add_beam_between((-40.0, truss_y, 15.0), (40.0, truss_y, 15.0), width=2.4, height=2.6)
            steel.add_beam_between((40.0, truss_y, 15.0), (76.0, truss_y, 24.2), width=2.4, height=2.6)
            for qx in (-30.0, 30.0):
                steel.add_box(
                    center=(qx, truss_y, 19.8),
                    size=(2.6, 2.6, 9.2),
                    units_per_tile=64.0,
                )

        # End buffer beams / headstocks (X = ±160, Z = 24..36u)
        for sx in (-1.0, 1.0):
            steel.add_box(
                center=(sx * 160.0, 0.0, 30.0),
                size=(4.0, 102.0, 12.0),
                units_per_tile=128.0,
            )
            # Corner steel angle gusset plates
            for sy in (-1.0, 1.0):
                iron.add_box(
                    center=(sx * 159.5, sy * 50.8, 30.0),
                    size=(6.2, 1.6, 12.2),
                    units_per_tile=48.0,
                )

        # Two inner longitudinal main stringer I-beams + 7 transverse crossbeams
        for sy in (-18.0, 18.0):
            steel.add_box(
                center=(0.0, sy, 30.4),
                size=(316.0, 3.6, 10.6),
                units_per_tile=128.0,
            )
        for cx in (-140.0, -104.0, -56.0, 0.0, 56.0, 104.0, 140.0):
            steel.add_box(
                center=(cx, 0.0, 30.8),
                size=(4.2, 92.0, 9.4),
                units_per_tile=128.0,
            )

        # Central underfloor air-brake cylinder & valve box
        iron.add_cylinder(
            center=(-6.0, -6.0, 21.0),
            radius=4.6,
            height=28.0,
            segments=10,
            rotation_deg=(0.0, 90.0, 0.0),
            units_per_tile=64.0,
        )
        iron.add_box(
            center=(12.0, 8.0, 21.5),
            size=(18.0, 12.0, 6.5),
            units_per_tile=64.0,
        )

        # 2. FOUR FLANGED SPOKED WHEELS, AXLES, AXLE BOXES & LEAF SPRINGS (Z = 0..25u)
        build_wheelset_lod0(iron, steel, -104.0)
        build_wheelset_lod0(iron, steel, 104.0)

        # 3. TWIN ROUND BUFFERS & CENTRAL COUPLING HOOKS AT ±X ENDS (X = ±162..±180)
        build_end_gear_lod0(iron, steel, -1.0)
        build_end_gear_lod0(iron, steel, 1.0)

        # 4. THICK WEATHERED TRANSVERSE TIMBER PLANK DECK (Z = 36..42u)
        # Solid inner deck sub-floor so zero gaps ever show between beveled plank seams
        wood.add_box(
            center=(0.0, 0.0, 38.0),
            size=(318.0, 102.0, 4.0),
            units_per_tile=128.0,
            swap_xy_on_z=True,
            scale_u=0.5,
            scale_v=1.0,
        )
        # 20 individual transverse timber deck planks (running across Y, along X = -160..+160)
        # Aligned to wood_m02's ~11-plank texture pitch (176u/tile => 16u physical plank = 1 board!)
        num_planks = 20
        deck_len = 320.0
        plank_pitch = deck_len / num_planks  # 16.0u each
        for i in range(num_planks):
            px = -deck_len * 0.5 + (i + 0.5) * plank_pitch
            # Deterministic board-grain shift along U and integer board index along V
            u_off = ((i * 37) % 11) * 0.085
            v_off = ((i * 3) % 11) / 11.0
            # Micro-height jitter <= 0.10u catches raking light while keeping deck cleanly walkable
            z_jit = ((i % 3) - 1) * 0.07
            wood.add_box(
                center=(px, 0.0, 39.2 + z_jit * 0.5),
                size=(plank_pitch - 0.65, 104.0, 5.6 + z_jit),
                units_per_tile=176.0,
                uv_offset=(u_off, v_off),
                swap_xy_on_z=True,
                scale_u=0.55,  # wood_m02 is 2:1 (2048x1024), restoring natural timber grain scale
                scale_v=1.0,
            )

        # 5. LOW STEEL EDGE RUB-RAILS & IRON STAKE POCKETS (Y = ±52..±56, Z = 32.5..43u)
        for sy in (-1.0, 1.0):
            # Side angle-iron rub-rail hugging the timber deck edge
            iron.add_box(
                center=(0.0, sy * 52.8, 39.2),
                size=(324.0, 1.8, 6.4),
                units_per_tile=96.0,
            )
            # Top lip flange of the side rub-rail
            iron.add_box(
                center=(0.0, sy * 51.6, 42.3),
                size=(324.0, 3.4, 0.8),
                units_per_tile=96.0,
            )
            # 6 pairs of heavy iron stake pockets (Rungentaschen) reaching Y = ±56.0 exact (112u width!)
            for sx_pos in (-140.0, -84.0, -28.0, 28.0, 84.0, 140.0):
                # Outer socket U-wall at Y = ±55.2..±56.0
                iron.add_box(
                    center=(sx_pos, sy * 55.2, 37.8),
                    size=(7.6, 1.6, 9.6),
                    units_per_tile=48.0,
                )
                # Left & right socket cheek walls connecting to side-sill/rub-rail
                for dx in (-3.1, 3.1):
                    iron.add_box(
                        center=(sx_pos + dx, sy * 53.0, 37.8),
                        size=(1.5, 4.4, 9.6),
                        units_per_tile=48.0,
                    )
                # Bottom retention plate
                iron.add_box(
                    center=(sx_pos, sy * 53.4, 33.0),
                    size=(7.6, 5.2, 1.4),
                    units_per_tile=48.0,
                )
                # Upper strap bracket gripping the deck side
                iron.add_box(
                    center=(sx_pos, sy * 52.2, 41.2),
                    size=(9.6, 2.8, 2.2),
                    units_per_tile=48.0,
                )

        # End deck-edge steel rub strips
        for sx in (-1.0, 1.0):
            iron.add_box(
                center=(sx * 161.2, 0.0, 39.0),
                size=(1.8, 107.0, 6.2),
                units_per_tile=96.0,
            )

        # 6. SHORT TIMBER END CHOCKS / CURBS WITH IRON STANCHION STRAPS (Z = 42..48u exact)
        for sx in (-1.0, 1.0):
            # Thick chamfered timber curb beam (Z = 42.0..47.4, capped to 48.0 by iron straps)
            wood.add_box(
                center=(sx * 156.5, 0.0, 44.7),
                size=(7.0, 104.0, 5.4),
                bevel_width=0.4,
                units_per_tile=176.0,
                uv_offset=(0.15, 0.25),
                swap_xy_on_z=True,
                scale_u=0.55,
                scale_v=1.0,
            )
            # 4 vertical iron end-stanchion straps clamping curb to buffer beam
            for sy_pos in (-47.0, -18.0, 18.0, 47.0):
                # Outer vertical strap
                iron.add_box(
                    center=(sx * 161.0, sy_pos, 41.0),
                    size=(2.0, 3.6, 13.6),
                    units_per_tile=48.0,
                )
                # Top cap strap wrapping over timber curb (top exactly Z = 48.0!)
                iron.add_box(
                    center=(sx * 156.5, sy_pos, 47.6),
                    size=(8.2, 3.6, 0.8),
                    units_per_tile=48.0,
                )
                # Inner backing bracket on deck side of curb
                iron.add_box(
                    center=(sx * 152.3, sy_pos, 44.6),
                    size=(1.4, 3.4, 5.4),
                    units_per_tile=48.0,
                )

        # Finalize the 3 combined material meshes (render_primitives == 3!)
        wood.finalize()
        steel.finalize()
        iron.finalize()

        # =====================================================================
        # CONVEX COLLISION HULLS (LOD0 ONLY; SEPARATE NON-OVERLAPPING BOXES)
        # =====================================================================
        # Chassis & wheels solid volume: Z = 4..36u
        prop_lib.add_col_box(
            "chassis",
            center=(0.0, 0.0, 20.0),
            size=(324.0, 102.0, 32.0),
            surface="metal",
        )
        # Smooth walkable flatbed timber deck: Z = 36..42u
        prop_lib.add_col_box(
            "deck",
            center=(0.0, 0.0, 39.0),
            size=(324.0, 108.0, 6.0),
            surface="wood",
        )
        # Short timber end curbs: Z = 42..48u (6u tall <= 18u player step-up height)
        prop_lib.add_col_box(
            "curb_front",
            center=(156.5, 0.0, 45.0),
            size=(7.0, 104.0, 6.0),
            surface="wood",
        )
        prop_lib.add_col_box(
            "curb_rear",
            center=(-156.5, 0.0, 45.0),
            size=(7.0, 104.0, 6.0),
            surface="wood",
        )

    else:
        # =====================================================================
        # LOD1: Simplified flatcar silhouette (~25-30% of LOD0 tris, ZERO col_*)
        # =====================================================================
        # Simplified timber deck slab (Z = 36..42u)
        wood.add_box(
            center=(0.0, 0.0, 39.0),
            size=(320.0, 104.0, 6.0),
            units_per_tile=176.0,
            swap_xy_on_z=True,
            scale_u=0.55,
            scale_v=1.0,
        )
        # Simplified timber end curbs (Z = 42..48u)
        for sx in (-1.0, 1.0):
            wood.add_box(
                center=(sx * 156.5, 0.0, 45.0),
                size=(7.0, 104.0, 6.0),
                units_per_tile=176.0,
                swap_xy_on_z=True,
                scale_u=0.55,
                scale_v=1.0,
            )

        # Simplified steel chassis frame & underframe truss silhouette (Z = 24..36u)
        steel.add_box(
            center=(0.0, 0.0, 30.0),
            size=(324.0, 102.0, 12.0),
            units_per_tile=128.0,
        )
        for sy in (-42.0, 42.0):
            steel.add_beam_between((-74.0, sy, 24.2), (-40.0, sy, 15.0), width=2.8, height=2.8)
            steel.add_beam_between((-40.0, sy, 15.0), (40.0, sy, 15.0), width=2.8, height=2.8)
            steel.add_beam_between((40.0, sy, 15.0), (74.0, sy, 24.2), width=2.8, height=2.8)

        # Simplified rub-rail edge + stake pocket silhouettes
        for sy in (-1.0, 1.0):
            iron.add_box(
                center=(0.0, sy * 53.0, 39.0),
                size=(324.0, 2.2, 6.4),
                units_per_tile=96.0,
            )
            for sx_pos in (-140.0, -84.0, -28.0, 28.0, 84.0, 140.0):
                iron.add_box(
                    center=(sx_pos, sy * 54.4, 37.8),
                    size=(7.6, 3.2, 9.6),
                    units_per_tile=48.0,
                )

        # Simplified 4 solid wheel cylinders + axles + axle-box & leaf-spring blocks (Z = 0..30u)
        for ax in (-104.0, 104.0):
            iron.add_cylinder(
                center=(ax, 0.0, 15.0),
                radius=2.5,
                height=90.0,
                segments=8,
                rotation_deg=(90.0, 0.0, 0.0),
                units_per_tile=48.0,
            )
            for sy in (-1.0, 1.0):
                iron.add_cylinder(
                    center=(ax, sy * 30.0, 15.0),
                    radius=15.0,
                    height=5.6,
                    segments=12,
                    rotation_deg=(90.0, 0.0, 0.0),
                    units_per_tile=48.0,
                )
                iron.add_box(
                    center=(ax, sy * 45.5, 16.5),
                    size=(14.0, 7.2, 10.0),
                    units_per_tile=48.0,
                )
                iron.add_box(
                    center=(ax, sy * 46.5, 22.2),
                    size=(36.0, 4.2, 4.0),
                    units_per_tile=48.0,
                )

        # Simplified twin stepped buffers, end stanchions & central hook block at ±X ends (reaching ±180.0 exact!)
        for sx in (-1.0, 1.0):
            for sy in (-32.0, 32.0):
                iron.add_cylinder(
                    center=(sx * 169.5, sy, 32.5),
                    radius=3.5,
                    height=15.0,
                    segments=8,
                    rotation_deg=(0.0, 90.0, 0.0),
                    units_per_tile=48.0,
                )
                iron.add_cylinder(
                    center=(sx * 178.8, sy, 32.5),
                    radius=6.0,
                    height=2.4,
                    segments=10,
                    rotation_deg=(0.0, 90.0, 0.0),
                    units_per_tile=48.0,
                )
            for sy_pos in (-47.0, -18.0, 18.0, 47.0):
                iron.add_box(
                    center=(sx * 161.0, sy_pos, 41.0),
                    size=(2.0, 3.6, 13.6),
                    units_per_tile=48.0,
                )
            iron.add_box(
                center=(sx * 166.0, 0.0, 27.0),
                size=(6.0, 5.5, 14.0),
                units_per_tile=48.0,
            )

        wood.finalize()
        steel.finalize()
        iron.finalize()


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
