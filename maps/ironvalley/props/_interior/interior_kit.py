"""Shared Blender kit for Iron Valley interior dressing props (maps/ironvalley/props/<name>/).

Every interior prop `build.py` is a short geometry function plus a SPEC dict; this module owns
the palette (stock W:ET textures by VFS path, the original textures from `gen_textures.py`, and
plain PBR factors), the common shape helpers, preview + GLB export, an automatic decimated LOD1
and the generated `prop.toml`.

Conventions (agreed with the Rust placement code in compounds/interiors.rs):
  * id Tech 3 Z-up, 32u = 1m, origin at the bottom-centre of the footprint, Z = 0 = resting surface.
  * Width along X, depth along Y. Wall-hugging / wall-mounted items have their back flush at
    Y = +depth/2 and face -Y.
  * Ceiling-hung items: origin at the top attachment point, hanging down along -Z.
  * Non-solid items carry zero col_* nodes (SPEC["solid"] = False).

Usage from a prop build.py:

    blender --background --python maps/ironvalley/props/<name>/build.py [-- --skip-preview]
"""

from __future__ import annotations

import json
import math
import subprocess
import sys
from pathlib import Path
from typing import Callable, Sequence

import bmesh
import bpy
from mathutils import Matrix, Vector

KIT_DIR = Path(__file__).resolve().parent
REPO_ROOT = KIT_DIR
for _c in [KIT_DIR, *KIT_DIR.parents]:
    if (_c / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = _c
        break
PIPE_DIR = REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"
sys.path.insert(0, str(PIPE_DIR))

import blender_mesh_kit as mk  # noqa: E402
import blender_prop_lib as prop_lib  # noqa: E402
from blender_mesh_kit import Acc, frame_from_axis, hash01, rot_deg  # noqa: E402,F401

TEX_DIR = KIT_DIR / "textures"
CACHE_DIR = Path("/var/tmp/etgold-prop-cache/_interior")  # /tmp has a stray .git on this box
MANIFEST = CACHE_DIR / "textures.json"

# key -> (vfs path, roughness, metallic, units_per_tile)
STOCK: dict[str, tuple[str, float, float, float]] = {
    "wood_polished": ("textures/chat_wood/chwood_c02", 0.55, 0.0, 64.0),
    "wood_dark": ("textures/chat_wood/chwood_c04", 0.6, 0.0, 64.0),
    "wood_light": ("textures/chateau/wood_c05", 0.8, 0.0, 64.0),
    "wood_plain": ("textures/wood/wood_m13", 0.85, 0.0, 64.0),
    "wood_rough": ("textures/wood/wood_m16", 0.9, 0.0, 64.0),
    "wood_planks": ("textures/wood/wood_m02", 0.9, 0.0, 96.0),
    "wood_grey": ("textures/wood/wood_c01", 0.9, 0.0, 96.0),
    "metal_dark": ("textures/metal_misc/metal_m04g2", 0.5, 0.7, 48.0),
    "metal_black": ("textures/metal_misc/ametal_m03", 0.55, 0.7, 48.0),
    "metal_rust": ("textures/metal_misc/metal_m06", 0.7, 0.6, 48.0),
    "metal_iron": ("textures/metal_misc/ametal_m01", 0.6, 0.7, 48.0),
    "metal_olive": ("textures/metal_misc/ametal_m04a", 0.55, 0.6, 48.0),
    "canvas_pale": ("textures/egypt_props_sd/siwa_canvas1", 0.95, 0.0, 64.0),
    "hay": ("textures/props/hay", 0.95, 0.0, 64.0),
    "stone_mill": ("textures/stone/mxrock1aa", 0.9, 0.0, 64.0),
}
# key -> (roughness, metallic, units_per_tile); albedo = textures/<key>_albedo.jpg
ORIGINAL: dict[str, tuple[float, float, float]] = {
    "wool_fieldgrey": (0.95, 0.0, 32.0),
    "wool_olive": (0.95, 0.0, 32.0),
    "wool_brown": (0.95, 0.0, 32.0),
    "tweed_dark": (0.95, 0.0, 32.0),
    "wool_shawl": (0.95, 0.0, 24.0),
    "wool_blackout": (0.95, 0.0, 32.0),
    "blanket_grey": (0.95, 0.0, 48.0),
    "linen_white": (0.9, 0.0, 32.0),
    "linen_stripe": (0.9, 0.0, 48.0),
    "gingham_red": (0.9, 0.0, 32.0),
    "canvas_olive": (0.92, 0.0, 64.0),
    "canvas_khaki": (0.92, 0.0, 64.0),
    "leather_brown": (0.7, 0.0, 24.0),
    "paint_fieldgrey": (0.6, 0.35, 32.0),
    "paint_olive": (0.6, 0.35, 32.0),
    "paint_black": (0.55, 0.4, 32.0),
    "paint_green": (0.6, 0.35, 32.0),
    "enamel_white": (0.3, 0.0, 16.0),
    "burlap_plain": (0.95, 0.0, 32.0),
    # decal sheets (mapped 0..1 with Kit.decal)
    "sack_mehl": (0.95, 0.0, 32.0),
    "sack_roggen": (0.95, 0.0, 32.0),
    "crate_spreng": (0.85, 0.0, 32.0),
    "crate_shell": (0.85, 0.0, 32.0),
    "ammo_box_stencil": (0.6, 0.35, 16.0),
    "clock_dial": (0.6, 0.0, 16.0),
    "switchboard_panel": (0.6, 0.2, 32.0),
    "scale_beam": (0.6, 0.3, 32.0),
}
# key -> (sRGB colour, roughness, metallic)
PLAIN: dict[str, tuple[tuple[float, float, float], float, float]] = {
    "brass": ((0.66, 0.50, 0.24), 0.35, 1.0),
    "steel": ((0.52, 0.53, 0.54), 0.35, 1.0),
    "iron_black": ((0.09, 0.09, 0.09), 0.6, 0.8),
    "rubber": ((0.06, 0.06, 0.06), 0.9, 0.0),
    "glass_green": ((0.16, 0.26, 0.16), 0.1, 0.0),
    "glass_clear": ((0.62, 0.68, 0.66), 0.05, 0.0),
    "bread": ((0.55, 0.36, 0.17), 0.85, 0.0),
    "bread_crust": ((0.40, 0.23, 0.10), 0.85, 0.0),
    "crockery_brown": ((0.40, 0.26, 0.15), 0.35, 0.0),
    "crockery_blue": ((0.25, 0.32, 0.48), 0.35, 0.0),
    "paper": ((0.82, 0.79, 0.68), 0.9, 0.0),
    "map_paper": ((0.74, 0.70, 0.55), 0.9, 0.0),
    "rope": ((0.52, 0.43, 0.29), 0.95, 0.0),
    "wax": ((0.86, 0.82, 0.70), 0.6, 0.0),
    "flame_dark": ((0.15, 0.12, 0.08), 0.8, 0.0),
    "red_paint": ((0.48, 0.10, 0.08), 0.6, 0.0),
    "white_paint": ((0.82, 0.80, 0.74), 0.6, 0.0),
    "cheese": ((0.78, 0.62, 0.30), 0.7, 0.0),
    "straw_basket": ((0.55, 0.42, 0.22), 0.9, 0.0),
    "apple": ((0.50, 0.14, 0.08), 0.5, 0.0),
    "lead_grey": ((0.30, 0.31, 0.32), 0.5, 0.8),
    "pipe_tin": ((0.58, 0.57, 0.52), 0.3, 1.0),
}


# --------------------------------------------------------------------------------------------
# Palette
# --------------------------------------------------------------------------------------------
def _ensure_textures() -> None:
    if not all((TEX_DIR / f"{k}_albedo.jpg").is_file() for k in ORIGINAL):
        subprocess.run(["python3", "-I", str(KIT_DIR / "gen_textures.py")], check=True)
    if not MANIFEST.is_file():
        CACHE_DIR.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["python3", "-I", str(PIPE_DIR / "et_textures.py"), "extract", *[v[0] for v in STOCK.values()],
             "--hd", "auto", "--out-dir", str(CACHE_DIR), "--manifest", str(MANIFEST)],
            check=False, stdout=subprocess.DEVNULL,
        )


class Kit:
    """Per-build palette + one `Acc` accumulator per (material, uv mode)."""

    def __init__(self, lod: int = 0):
        self.lod = lod
        self.manifest = prop_lib.load_preview_manifest(MANIFEST) if MANIFEST.is_file() else {}
        self.mats: dict[str, bpy.types.Material] = {}
        self.used: dict[str, str] = {}  # key -> source kind
        self.accs: dict[tuple[str, bool], Acc] = {}

    # materials -------------------------------------------------------------------------------
    def mat(self, key: str) -> bpy.types.Material:
        if key in self.mats:
            return self.mats[key]
        if key in STOCK:
            path, rough, metal, _ = STOCK[key]
            m = prop_lib.make_vfs_material(path, roughness=rough, metallic=metal, preview_manifest=self.manifest)
            self.used[key] = "vfs"
        elif key in ORIGINAL:
            rough, metal, _ = ORIGINAL[key]
            m = prop_lib.make_original_material(
                f"ironvalley_interior_{key}", TEX_DIR / f"{key}_albedo.jpg", roughness=rough, metallic=metal
            )
            self.used[key] = "original"
        elif key in PLAIN:
            rgb, rough, metal = PLAIN[key]
            m = bpy.data.materials.new(f"ironvalley_interior_{key}")
            m["etgold_material_source"] = "factor"
            m.use_backface_culling = True
            _, bsdf = prop_lib._ensure_principled(m)
            bsdf.inputs["Base Color"].default_value = (*[prop_lib.srgb_to_linear(c) for c in rgb], 1.0)
            bsdf.inputs["Roughness"].default_value = rough
            bsdf.inputs["Metallic"].default_value = metal
            self.used[key] = "factor"
        else:
            raise KeyError(f"unknown interior material '{key}'")
        self.mats[key] = m
        return m

    def __getitem__(self, key: str) -> Acc:
        return self.acc(key)

    def acc(self, key: str, *, box_uv: bool = True) -> Acc:
        k = (key, box_uv)
        if k not in self.accs:
            upt = STOCK.get(key, (None, 0, 0, 64.0))[3] if key in STOCK else ORIGINAL.get(key, (0, 0, 32.0))[2]
            self.accs[k] = Acc(f"{key}{'' if box_uv else '_decal'}", self.mat(key), units_per_tile=upt, box_uv=box_uv)
        return self.accs[k]

    def decal(self, key: str, center, right, up, w: float, h: float, uv_rect=(0.0, 0.0, 1.0, 1.0), *, offset: float = 0.05):
        """Flat decal quad (stencil / dial / label) facing `right x up`, pushed out by `offset`."""
        r, u = Vector(right).normalized(), Vector(up).normalized()
        n = r.cross(u).normalized()
        self.acc(key, box_uv=False).card(Vector(center) + n * offset, r, u, w, h, uv_rect)

    def seg(self, n: int) -> int:
        return n if self.lod == 0 else max(4, n // 2)

    def link(self) -> None:
        for a in self.accs.values():
            a.link()


# --------------------------------------------------------------------------------------------
# Shape helpers (all in id Tech 3 Z-up units)
# --------------------------------------------------------------------------------------------
def lathe(acc: Acc, profile: Sequence[tuple[float, float]], *, seg: int = 12, center=(0.0, 0.0, 0.0),
          axis=(0.0, 0.0, 1.0), cap_bottom: bool = True, cap_top: bool = True, smooth: bool = True,
          scale_xy=(1.0, 1.0)) -> None:
    """Revolve `(radius, height)` points (bottom -> top) about `axis` through `center`."""
    bm = bmesh.new()
    uv = bm.loops.layers.uv.verify()
    rings = []
    for r, z in profile:
        ring = []
        for i in range(seg):
            a = 2.0 * math.pi * i / seg
            ring.append(bm.verts.new((r * math.cos(a) * scale_xy[0], r * math.sin(a) * scale_xy[1], z)))
        rings.append(ring)
    for k in range(len(rings) - 1):
        for i in range(seg):
            j = (i + 1) % seg
            try:
                f = bm.faces.new((rings[k][i], rings[k][j], rings[k + 1][j], rings[k + 1][i]))
                f.smooth = smooth
            except ValueError:
                pass
    if cap_bottom and profile[0][0] > 1e-4:
        f = bm.faces.new(list(reversed(rings[0])))
        f.smooth = False
    if cap_top and profile[-1][0] > 1e-4:
        f = bm.faces.new(rings[-1])
        f.smooth = False
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-4)
    m = Matrix.Translation(Vector(center)) @ frame_from_axis(Vector(axis)).to_4x4()
    acc._append(bm, m)


def torus(acc: Acc, center, axis, R: float, r: float, *, seg: int = 12, rseg: int = 6, arc: float = 360.0) -> None:
    bm = bmesh.new()
    n_major = seg if arc >= 360.0 else seg + 1
    rings = []
    for i in range(n_major):
        a = math.radians(arc) * i / seg
        c = Vector((R * math.cos(a), R * math.sin(a), 0.0))
        out = Vector((math.cos(a), math.sin(a), 0.0))
        ring = [bm.verts.new(c + out * (r * math.cos(2 * math.pi * k / rseg)) + Vector((0, 0, r * math.sin(2 * math.pi * k / rseg))))
                for k in range(rseg)]
        rings.append(ring)
    for i in range(n_major if arc >= 360.0 else n_major - 1):
        j = (i + 1) % n_major
        for k in range(rseg):
            l = (k + 1) % rseg
            f = bm.faces.new((rings[i][k], rings[j][k], rings[j][l], rings[i][l]))
            f.smooth = True
    m = Matrix.Translation(Vector(center)) @ frame_from_axis(Vector(axis)).to_4x4()
    acc._append(bm, m)


def grid_solid(acc: Acc, nx: int, ny: int, fn: Callable[[float, float], tuple[float, float, float]],
               back_fn: Callable[[float, float], tuple[float, float, float]] | None = None, *, smooth: bool = True) -> None:
    """Closed slab between two parametric sheets fn(u,v) (front) and back_fn(u,v) (back), u,v in [0,1].

    Front faces are wound outward from `fn`; boundaries are stitched so the result is watertight.
    """
    bm = bmesh.new()
    F = [[bm.verts.new(fn(i / nx, j / ny)) for i in range(nx + 1)] for j in range(ny + 1)]
    B = [[bm.verts.new(back_fn(i / nx, j / ny)) for i in range(nx + 1)] for j in range(ny + 1)] if back_fn else None
    for j in range(ny):
        for i in range(nx):
            f = bm.faces.new((F[j][i], F[j][i + 1], F[j + 1][i + 1], F[j + 1][i]))
            f.smooth = smooth
            if B:
                g = bm.faces.new((B[j][i], B[j + 1][i], B[j + 1][i + 1], B[j][i + 1]))
                g.smooth = smooth
    if B:
        edges = [(F[0][i], F[0][i + 1], B[0][i + 1], B[0][i]) for i in range(nx)]
        edges += [(F[ny][i + 1], F[ny][i], B[ny][i], B[ny][i + 1]) for i in range(nx)]
        edges += [(F[j + 1][0], F[j][0], B[j][0], B[j + 1][0]) for j in range(ny)]
        edges += [(F[j][nx], F[j + 1][nx], B[j + 1][nx], B[j][nx]) for j in range(ny)]
        for q in edges:
            try:
                f = bm.faces.new(q)
                f.smooth = False
            except ValueError:
                pass
    bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-3)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    acc._append(bm, Matrix.Identity(4))


def hanging_cloth(acc: Acc, *, top_center, width_top: float, width_bottom: float, length: float,
                  depth: float, folds: int = 3, fold_amp: float = 1.2, seed: float = 0.0,
                  flare: float = 0.0, nx: int = 10, ny: int = 6, back_y: float | None = None) -> None:
    """Garment / curtain hanging from a point or rail against a wall (back at +Y, bulging to -Y)."""
    cx, cy, cz = top_center
    by = cy if back_y is None else back_y

    def front(u, v):
        w = width_top + (width_bottom - width_top) * v
        x = cx + (u - 0.5) * w + flare * (u - 0.5) * v * v
        z = cz - v * length
        bulge = depth * math.sin(math.pi * u) ** 0.6 * (0.55 + 0.45 * math.sin(math.pi * min(1.0, v * 1.2)))
        fold = fold_amp * math.sin(u * folds * 2 * math.pi + seed) * (0.3 + 0.7 * v)
        hem = 0.6 * math.sin(u * 7.0 + seed * 3) * v ** 4
        return (x, by - max(0.3, bulge + fold), z + hem)

    def back(u, v):
        x, _, z = front(u, v)
        return (x, by, z)

    grid_solid(acc, nx, ny, front, back)


def drape(acc: Acc, x0: float, x1: float, y0: float, y1: float, height: Callable[[float, float], float], *,
          nx: int = 12, ny: int = 8, z0: float = 0.0, smooth: bool = True) -> None:
    """Closed heightfield (tarp / blanket / sack pile): top z = height(x, y), skirt down to z0."""
    def top(u, v):
        x, y = x0 + (x1 - x0) * u, y0 + (y1 - y0) * v
        return (x, y, max(z0 + 0.05, height(x, y)))

    def bot(u, v):
        x, y = x0 + (x1 - x0) * u, y0 + (y1 - y0) * v
        return (x, y, z0)

    grid_solid(acc, nx, ny, top, bot, smooth=smooth)


def plank_box(acc: Acc, lo, hi, *, bevel: float = 0.3) -> None:
    acc.box_minmax(lo, hi, bevel=bevel)


def col_box(label: str, lo, hi, *, surface: str = "wood", rot_z: float = 0.0) -> None:
    mk.col_box_minmax(label, lo, hi, surface=surface, rot_z=rot_z)


# --------------------------------------------------------------------------------------------
# Build driver
# --------------------------------------------------------------------------------------------
def _parse_args():
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    return {"skip_preview": "--skip-preview" in argv}


def _write_toml(prop_dir: Path, spec: dict, used: dict[str, str], has_lod1: bool) -> None:
    name = prop_dir.name
    dims = spec["dims"]
    lines = [
        f"# ETGold prop manifest for ironvalley/{name} (generated by build.py via _interior/interior_kit.py)",
        "",
        "[prop]",
        'map = "ironvalley"',
        f'name = "{name}"',
        f'category = "{spec.get("category", "clutter")}"',
        f"solid = {'true' if spec['solid'] else 'false'}",
        f"has_lod1 = {'true' if has_lod1 else 'false'}",
        "wind_sway = false",
        "# Bounding dimensions in id Tech 3 Z-up units (W along X, D along Y, H along Z; 32u = 1m)",
        f"dimensions_et = [{float(dims[0])}, {float(dims[1])}, {float(dims[2])}]",
        'forward_axis = "-Y"',
        f'# Interior layer: wall | ceiling | tabletop | floor | wall_hug',
        f'layer = "{spec["layer"]}"',
        f'origin = "{spec.get("origin", "bottom_centre")}"',
        f'description = "{spec["desc"]}"',
        "",
    ]
    for key, kind in used.items():
        lines.append("[[material]]")
        lines.append(f'slot = "{key}"')
        if kind == "vfs":
            path, rough, metal, _ = STOCK[key]
            lines += ['source = "vfs"', f'vfs_path = "{path}"', f"roughness = {rough}", f"metallic = {metal}"]
        elif kind == "original":
            rough, metal, _ = ORIGINAL[key]
            lines += [
                f'name = "ironvalley_interior_{key}"', 'source = "original"',
                f'albedo = "../_interior/textures/{key}_albedo.jpg"', 'license = "Original / ETGold (procedural, gen_textures.py)"',
                f"roughness = {rough}", f"metallic = {metal}",
            ]
        else:
            rgb, rough, metal = PLAIN[key]
            lines += ['source = "factor"', f"base_srgb = [{rgb[0]}, {rgb[1]}, {rgb[2]}]", f"roughness = {rough}", f"metallic = {metal}"]
        lines.append("")
    (prop_dir / "prop.toml").write_text("\n".join(lines), encoding="utf-8")


def _bounds() -> tuple[Vector, Vector]:
    lo = Vector((1e9, 1e9, 1e9))
    hi = Vector((-1e9, -1e9, -1e9))
    for obj in bpy.context.scene.objects:
        if obj.type != "MESH" or prop_lib.is_collision_obj(obj):
            continue
        for v in obj.data.vertices:
            w = obj.matrix_world @ v.co
            lo = Vector(map(min, lo, w))
            hi = Vector(map(max, hi, w))
    return lo, hi


def run(build_file: str, spec: dict, build: Callable[[Kit], None]) -> None:
    """Build LOD0 (+ preview sheet + collision), optional decimated LOD1, and prop.toml."""
    prop_dir = Path(build_file).resolve().parent
    name = prop_dir.name
    args = _parse_args()
    _ensure_textures()

    prop_lib.reset_scene()
    kit = Kit(0)
    build(kit)
    kit.link()
    lo, hi = _bounds()
    # recentre the footprint on the origin in X/Y (Z untouched: floor / ceiling origin is authored)
    shift = Vector((-(lo.x + hi.x) * 0.5, -(lo.y + hi.y) * 0.5, 0.0))
    if spec.get("recentre", True) and shift.length > 1e-3:
        for obj in bpy.context.scene.objects:
            if obj.type == "MESH":
                obj.data.transform(Matrix.Translation(shift))
        lo, hi = _bounds()
    size = hi - lo
    spec = dict(spec)
    spec["dims"] = tuple(round(float(v) * 2.0) / 2.0 for v in size)
    print(f"[interior] {name}: bounds lo=({lo.x:.1f},{lo.y:.1f},{lo.z:.1f}) hi=({hi.x:.1f},{hi.y:.1f},{hi.z:.1f}) "
          f"size=({size.x:.1f},{size.y:.1f},{size.z:.1f})")
    if not args["skip_preview"]:
        prop_lib.render_preview_sheet(prop_dir / "preview.png", panel_size=320, samples=12,
                                      show_collision_panel=bool(spec["solid"]))
    prop_lib.export_glb(prop_dir / f"{name}.glb", include_collision=True)

    has_lod1 = bool(spec.get("lod1", False))
    if has_lod1:
        for obj in list(bpy.context.scene.objects):
            if obj.type == "MESH" and prop_lib.is_collision_obj(obj):
                bpy.data.objects.remove(obj, do_unlink=True)
        for obj in bpy.context.scene.objects:
            if obj.type == "MESH" and len(obj.data.polygons) > 24:
                mod = obj.modifiers.new("lod1", "DECIMATE")
                mod.ratio = float(spec.get("lod1_ratio", 0.35))
                mod.use_collapse_triangulate = True
        prop_lib.export_glb(prop_dir / f"{name}_lod1.glb", include_collision=False)
    else:
        stale = prop_dir / f"{name}_lod1.glb"
        if stale.exists():
            stale.unlink()
    _write_toml(prop_dir, spec, kit.used, has_lod1)
    print(f"[interior] {name}: wrote {name}.glb{' + lod1' if has_lod1 else ''}")


# --------------------------------------------------------------------------------------------
# Shared dressing shapes
# --------------------------------------------------------------------------------------------
STAHLHELM = [(0.0, 6.2), (2.2, 6.0), (3.6, 5.3), (4.4, 4.2), (4.7, 3.0), (4.85, 2.0), (5.4, 0.8),
             (5.9, 0.0), (5.5, 0.0), (4.5, 1.2), (2.0, 1.6), (0.0, 1.7)]
BRODIE = [(0.0, 3.8), (2.0, 3.6), (3.2, 2.8), (3.8, 1.5), (3.95, 0.8), (5.9, 0.45), (6.15, 0.2),
          (5.95, 0.0), (3.9, 0.35), (2.0, 0.9), (0.0, 1.0)]


def helmet(acc: Acc, kind: str, *, center=(0.0, 0.0, 0.0), axis=(0.0, 0.0, 1.0), scale: float = 1.0, seg: int = 16) -> None:
    """Steel helmet shell ('axis' = flared coal-scuttle, 'allied' = wide-brim bowl). Rim at local z = 0."""
    prof = STAHLHELM if kind == "axis" else BRODIE
    sxy = (1.0, 0.88) if kind == "axis" else (1.0, 0.92)
    lathe(acc, [(r * scale, z * scale) for r, z in prof], seg=seg, center=center, axis=axis,
          cap_bottom=False, cap_top=False, scale_xy=sxy)


def coat(acc: Acc, *, peg, length: float, shoulder: float, hem: float, depth: float, seed: float = 0.0,
         back_y: float, nx: int = 9, ny: int = 7, collar: Acc | None = None) -> None:
    """Coat / greatcoat hanging by its loop from `peg` (x, y, z) against the wall at back_y."""
    px, py, pz = peg

    def width(v: float) -> float:
        if v < 0.12:
            return 1.5 + (shoulder - 1.5) * (v / 0.12) ** 0.7
        return shoulder + (hem - shoulder) * ((v - 0.12) / 0.88)

    def front(u, v):
        w = width(v)
        x = px + (u - 0.5) * w
        z = pz - v * length
        s = math.sin(math.pi * u) ** 0.7
        bulge = depth * s * min(1.0, 0.35 + v * 2.2) * (1.0 - 0.25 * v)
        fold = 0.9 * math.sin(u * 5.0 * math.pi + seed) * v
        return (x, back_y - max(0.4, bulge + fold), z + 0.5 * math.sin(u * 6.0 + seed) * v ** 3)

    def back(u, v):
        x, _, z = front(u, v)
        return (x, back_y, z)

    grid_solid(acc, nx, ny, front, back)
    # sleeves hanging down the sides, slightly forward of the body
    for side in (-1.0, 1.0):
        top = Vector((px + side * shoulder * 0.42, back_y - depth * 0.55, pz - length * 0.13))
        bot = Vector((px + side * shoulder * 0.47, back_y - depth * 0.8, pz - length * 0.62))
        acc.cyl(top, bot, shoulder * 0.13, shoulder * 0.15, seg=6)
        acc.cyl(bot, bot + Vector((0.0, 0.0, -0.6)), shoulder * 0.16, shoulder * 0.16, seg=6)
    if collar is not None:
        collar.box_minmax((px - shoulder * 0.32, back_y - depth * 0.55, pz - length * 0.14),
                          (px + shoulder * 0.32, back_y - 0.2, pz - length * 0.06), bevel=0.4)


def peg_rail(acc: Acc, pegs: Acc, *, width: float, z: float, back_y: float, n: int, board_h: float = 4.0,
             peg_len: float = 3.0) -> list[tuple[float, float, float]]:
    """Wall board with `n` turned pegs; returns each peg tip (x, y, z)."""
    acc.box_minmax((-width / 2, back_y - 1.2, z - board_h / 2), (width / 2, back_y, z + board_h / 2), bevel=0.25)
    tips = []
    for i in range(n):
        x = -width / 2 + width * (i + 0.5) / n
        pegs.cyl((x, back_y - 1.2, z), (x, back_y - 1.2 - peg_len, z + 0.6), 0.55, 0.45, seg=6)
        pegs.sphere((x, back_y - 1.2 - peg_len, z + 0.65), 0.7, seg=6, rings=4)
        tips.append((x, back_y - 1.2 - peg_len * 0.5, z))
    return tips


def col_hull(label: str, points, *, surface: str = "", clip: bool = False) -> None:
    prop_lib.add_col_hull(label, points, surface=surface, clip=clip)


def col_from_height(label: str, height: Callable[[float, float], float], x0: float, x1: float, y0: float, y1: float, *,
                    nx: int = 4, ny: int = 3, surface: str = "", inset: float = 0.5) -> None:
    """Convex hull under a heightfield region (top samples + their floor footprint), shrunk by `inset` in Z."""
    pts = []
    for i in range(nx):
        for j in range(ny):
            x = x0 + (x1 - x0) * i / (nx - 1)
            y = y0 + (y1 - y0) * j / (ny - 1)
            pts.append((x, y, max(1.0, height(x, y) - inset)))
    pts += [(x0, y0, 0.0), (x1, y0, 0.0), (x0, y1, 0.0), (x1, y1, 0.0)]
    prop_lib.add_col_hull(label, pts, surface=surface)


def arg(name: str, default: float) -> float:
    """Numeric build parameter from `blender ... -- --name value`."""
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    flag = f"--{name}"
    if flag in argv:
        return float(argv[argv.index(flag) + 1])
    return default
