"""Set-dressing builder on top of bkit.BB for Dublon Island (Blender).

Adds what the small period props need beyond the building kit:

* `@key` materials: original embedded textures (thatch, woven mat, tatami, kanji sign atlas,
  noren, flag, chart, sake cask wrap) and flat `factor` colours (cloth, glaze, paint).
* lathed solids from an (r, z) profile, yawed / pitched boxes, struts, spoked and tyred wheels,
  sandbag courses.
* custom-UV quads and wrapped cylinders (signs, flags, labels) emitted after the kit geometry.
* extra convex collision hulls that are not tied to one visual box.

Conventions: id Tech 3 Z-up, 32 u = 1 m, origin on the ground at the footprint centre.
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parent / "buildings"))
import bkit as B  # noqa: E402
import dublon_kit as K  # noqa: E402
from bkit import BB  # noqa: E402
from dublon_kit import Acc, Vector, prop_lib  # noqa: E402

import bmesh  # noqa: E402
from mathutils import Matrix  # noqa: E402

TEX = HERE / "textures"

# Stock W:ET textures used by the dressing set in addition to bkit's (VFS path only).
T_BAGS = "@burlap"
T_CANVAS = "textures/egypt_props_sd/siwa_canvas1"
T_ROPE = "textures/props/rope_m01"
T_BURNT = "textures/rubble/burn_flr_m01"
T_PALM = "@palmlog"
T_CRATE = "textures/props/box_m05a"
T_ROCK = K.TEX_ROCK
T_PLANKS = K.TEX_PLANKS
# 256^2 copies of the map's own terrain albedos (embedded, like the foliage basalt set) so
# earthworks carry exactly the ground's palette.
T_EARTH = "@earth"
T_SAND = "@sand"
T_TURF = "@turf"

# key: (material name, file, roughness, double sided, units per UV tile)
ORIGINAL = {
    "@wreck": ("dublon_wreck_paint", "wreck_paint.jpg", 0.83, False, 72.0),
    "@jar": ("dublon_glaze_brown", "glaze_brown.jpg", 0.55, False, 64.0),
    "@jar_dark": ("dublon_glaze_black", "glaze_black.jpg", 0.49, False, 64.0),
    "@burlap": ("dublon_burlap", "burlap.jpg", 0.95, False, 40.0),
    "@palmlog": ("dublon_palm_log", "palm_log.jpg", 0.95, False, 56.0),
    "@earth": ("dublon_earthwork_mud", "earth.jpg", 0.95, False, 192.0),
    "@sand": ("dublon_earthwork_sand", "sand.jpg", 0.95, False, 192.0),
    "@turf": ("dublon_earthwork_turf", "turf.jpg", 0.95, False, 192.0),
    "@thatch": ("dublon_thatch", "thatch.jpg", 0.95, False, 160.0),
    "@mat": ("dublon_woven_mat", "woven_mat.jpg", 0.9, False, 72.0),
    "@tatami": ("dublon_tatami", "tatami.jpg", 0.9, False, 48.0),
    "@signs": ("dublon_signs_kanji", "signs_kanji.jpg", 0.85, False, 64.0),
    "@noren": ("dublon_noren", "noren.jpg", 0.9, True, 64.0),
    "@hinomaru": ("dublon_hinomaru", "hinomaru.jpg", 0.9, True, 64.0),
    "@chart": ("dublon_chart_truk", "chart_truk.jpg", 0.85, False, 64.0),
    "@sake": ("dublon_sake_komo", "sake_komo.jpg", 0.9, False, 64.0),
}
# key: (material name, sRGB, roughness, metallic)
FACTOR = {
    "@indigo": ("dublon_cloth_indigo", (0.15, 0.19, 0.33), 0.92, 0.0),
    "@red_cloth": ("dublon_cloth_madder", (0.52, 0.16, 0.14), 0.92, 0.0),
    "@white_cloth": ("dublon_cloth_white", (0.80, 0.78, 0.71), 0.92, 0.0),
    "@ceramic": ("dublon_glaze_brown", (0.30, 0.19, 0.12), 0.38, 0.0),
    "@ceramic_dark": ("dublon_glaze_black", (0.11, 0.10, 0.09), 0.32, 0.0),
    "@enamel": ("dublon_enamel_white", (0.80, 0.80, 0.76), 0.35, 0.0),
    "@bronze": ("dublon_bronze", (0.38, 0.30, 0.16), 0.45, 0.85),
    "@iron": ("dublon_cast_iron", (0.10, 0.10, 0.10), 0.6, 0.6),
    "@husk": ("dublon_coconut_husk", (0.33, 0.24, 0.15), 0.95, 0.0),
    "@copra": ("dublon_coconut_meat", (0.84, 0.81, 0.72), 0.8, 0.0),
    "@fish": ("dublon_dried_fish", (0.47, 0.42, 0.33), 0.75, 0.0),
    "@paper": ("dublon_lantern_paper", (0.86, 0.76, 0.56), 0.8, 0.0),
    "@red_paint": ("dublon_paint_red", (0.60, 0.15, 0.12), 0.7, 0.0),
    "@white_paint": ("dublon_paint_white", (0.82, 0.80, 0.74), 0.7, 0.0),
    "@glass": ("dublon_lens_glass", (0.20, 0.25, 0.27), 0.15, 0.0),
    "@taro": ("dublon_produce_green", (0.30, 0.40, 0.20), 0.85, 0.0),
    "@yam": ("dublon_produce_brown", (0.42, 0.30, 0.20), 0.9, 0.0),
    "@heri": ("dublon_tatami_border", (0.10, 0.12, 0.16), 0.9, 0.0),
    "@ash": ("dublon_ash", (0.46, 0.45, 0.43), 0.95, 0.0),
}

B.UV_TILE.update({k: v[4] for k, v in ORIGINAL.items()})
B.UV_TILE.update({T_CANVAS: 96.0, T_ROPE: 24.0, T_BURNT: 96.0,
                  T_CRATE: 48.0, T_ROCK: 112.0, T_PLANKS: 64.0})


class LazyMats(dict):
    """`BB.extra` stand-in that builds `@key` materials on first use."""

    def __init__(self, mats: K.Mats):
        super().__init__()
        self.mats = mats

    def __contains__(self, key):
        return isinstance(key, str) and key.startswith("@")

    def __missing__(self, key):
        if key in ORIGINAL:
            name, fn, rough, two, _tile = ORIGINAL[key]
            mat = self.mats.original(name, TEX / fn, rough=rough, double_sided=two)
        else:
            name, srgb, rough, metal = FACTOR[key]
            mat = self.mats.factor(name, srgb, rough=rough, metal=metal)
        self[key] = mat
        return mat


def rot(yaw=0.0, pitch=0.0, roll=0.0) -> Matrix:
    """Yaw about Z, then pitch about the local Y axis (nose up positive), then roll about X."""
    return (Matrix.Rotation(math.radians(yaw), 4, "Z") @ Matrix.Rotation(math.radians(-pitch), 4, "Y")
            @ Matrix.Rotation(math.radians(roll), 4, "X"))


class DB(BB):
    def __init__(self, lod1: bool):
        super().__init__(lod1)
        self.extra = LazyMats(self.m)
        self.cols: list[tuple[list, str, bool]] = []
        self.quads: list[tuple] = []
        self.wraps: list[tuple] = []

    # ---------------- small solids ----------------
    def strut(self, mat, a, c, w, d=None, lod="both"):
        self.items.append((mat, "prism", (tuple(a), tuple(c), w, w if d is None else d), None, False, lod))

    def rbox(self, mat, center, size, yaw=0.0, pitch=0.0, roll=0.0, col=None, lod="both", clip=False):
        """Box of `size` centred on `center`, rotated (see `rot`)."""
        m = Matrix.Translation(center) @ rot(yaw, pitch, roll)
        h = [s / 2 for s in size]
        pts = [m @ Vector((x, y, z)) for x in (-h[0], h[0]) for y in (-h[1], h[1]) for z in (-h[2], h[2])]
        self.hull(mat, pts, col=col, clip=clip, lod=lod)

    def lathe(self, mat, cx, cy, profile, seg=10, col=None, lod="both"):
        """Solid of revolution about the vertical through (cx, cy); `profile` = [(r, z), ...]."""
        for (r0, z0), (r1, z1) in zip(profile[:-1], profile[1:]):
            if abs(z1 - z0) < 0.05:
                continue
            self.cyl(mat, (cx, cy, z0), (cx, cy, z1), max(r0, 0.05), max(r1, 0.05), seg=seg, col=None, lod=lod)
        if col is not None:
            rmax = max(r for r, _ in profile)
            zs = [z for _, z in profile]
            self.colcyl((cx, cy), rmax, min(zs), max(zs), col)

    def colbox(self, lo, hi, surface="", clip=False):
        self.items.append((None, "colbox", (tuple(lo), tuple(hi)), surface, clip, "both"))

    def colhull(self, pts, surface="", clip=False):
        self.cols.append(([tuple(p) for p in pts], surface, clip))

    def colcyl(self, cxy, r, z0, z1, surface="", clip=False, n=8):
        self.colhull([(cxy[0] + r * math.cos(2 * math.pi * k / n), cxy[1] + r * math.sin(2 * math.pi * k / n), z)
                      for k in range(n) for z in (z0, z1)], surface, clip)

    def wheel(self, c, r, w, axis="y", spokes=0, tyre=B.T_DARK, hub=B.T_RUST, lod="both"):
        """Solid tyred wheel (`spokes` = 0) or spoked cart wheel on a horizontal axle."""
        c = Vector(c)
        ax = Vector((1, 0, 0)) if axis == "x" else Vector((0, 1, 0))
        side = Vector((0, 1, 0)) if axis == "x" else Vector((1, 0, 0))
        up = Vector((0, 0, 1))
        if spokes == 0:
            self.cyl(tyre, c - ax * w / 2, c + ax * w / 2, r, seg=12, col=None, lod=lod)
            self.cyl(hub, c - ax * (w / 2 + 0.8), c + ax * (w / 2 + 0.8), r * 0.52, seg=8, col=None, lod="lod0")
            return
        n = 8 if self.lod1 else 12
        ring = [c + (side * math.cos(2 * math.pi * k / n) + up * math.sin(2 * math.pi * k / n)) * r for k in range(n)]
        for p, q in zip(ring, ring[1:] + ring[:1]):
            self.strut(tyre, p, q, w, lod=lod)
        for k in range(spokes):
            a = 2 * math.pi * (k + 0.5) / spokes
            self.strut(hub, c, c + (side * math.cos(a) + up * math.sin(a)) * (r - 1), 1.7, lod="lod0")
        self.cyl(hub, c - ax * (w / 2 + 1.5), c + ax * (w / 2 + 1.5), 3.2, seg=8, col=None, lod=lod)

    def bag(self, center, yaw=0.0, size=(30.0, 16.0, 12.0), lod="both"):
        """One filled sandbag (beveled in LOD0, plain box in LOD1)."""
        if abs(yaw) < 0.01 and not self.lod1:
            lo = [c - s / 2 for c, s in zip(center, size)]
            hi = [c + s / 2 for c, s in zip(center, size)]
            self.box(T_BAGS, lo, hi, col=None, lod=lod, bevel=3.2)
        else:
            self.rbox(T_BAGS, center, size, yaw=yaw, lod=lod)

    # ---------------- custom UV pieces (emitted after the kit geometry) ----------------
    def quad(self, key, center, normal, up, w, h, uv=(0.0, 0.0, 1.0, 1.0), two_sided=False, lod="both"):
        """Flat rectangle facing `normal`; `uv` = (u0, v0, u1, v1) with v0 at the bottom edge."""
        self.quads.append((key, Vector(center), Vector(normal).normalized(), Vector(up).normalized(), w, h, uv, lod))
        if two_sided:
            self.quads.append((key, Vector(center) - Vector(normal).normalized() * 0.06, -Vector(normal).normalized(),
                               Vector(up).normalized(), w, h, (uv[2], uv[1], uv[0], uv[3]), lod))

    def wrap(self, key, cx, cy, z0, z1, r0, r1=None, seg=12, turns=1.0, lod="both", phase=0.0):
        """Vertical cylinder side with the texture wrapped `turns` times around it; `phase` is
        the U coordinate at the +X meridian."""
        self.wraps.append((key, cx, cy, z0, z1, r0, r0 if r1 is None else r1, seg, turns, lod, phase))

    def finish(self, collide: bool):
        self.emit(collide)
        accs: dict[str, tuple[Acc, list]] = {}

        def acc_for(key):
            if key not in accs:
                accs[key] = (Acc(self.extra[key].name + "_uv", self.extra[key], box_uv=False), [])
            return accs[key]

        for key, c, n, u, w, h, uv, lod in self.quads:
            if self.lod1 and lod == "lod0":
                continue
            a, want = acc_for(key)
            r = u.cross(n)
            hw, hh = w / 2, h / 2
            u0, v0, u1, v1 = uv
            a.poly([c - r * hw - u * hh, c + r * hw - u * hh, c + r * hw + u * hh, c - r * hw + u * hh],
                   [(u0, v0), (u1, v0), (u1, v1), (u0, v1)])
            want.append(n)
        for key, cx, cy, z0, z1, r0, r1, seg, turns, lod, ph in self.wraps:
            if self.lod1 and lod == "lod0":
                continue
            a, want = acc_for(key)
            s = max(6, seg // 2) if self.lod1 else seg
            for k in range(s):
                a0, a1 = 2 * math.pi * k / s, 2 * math.pi * (k + 1) / s
                p = [Vector((cx + rr * math.cos(aa), cy + rr * math.sin(aa), zz))
                     for (aa, rr, zz) in ((a0, r0, z0), (a1, r0, z0), (a1, r1, z1), (a0, r1, z1))]
                ua, ub = k / s * turns + ph, (k + 1) / s * turns + ph
                a.poly(p, [(ua, 0), (ub, 0), (ub, 1), (ua, 1)], smooth=True)
                am = (a0 + a1) / 2
                want.append(Vector((math.cos(am), math.sin(am), 0)))
        for a, want in accs.values():
            obj = K.link_acc(a, recalc=False, sharp_deg=60.0)
            if obj is None:
                continue
            bm = bmesh.new()
            bm.from_mesh(obj.data)
            bm.faces.ensure_lookup_table()
            for f, n in zip(bm.faces, want):  # linking re-runs a region recalc: restore the facing
                f.normal_update()
                if f.normal.dot(n) < 0:
                    f.normal_flip()
            bm.to_mesh(obj.data)
            bm.free()
            obj.data.update()
        if collide and not self.lod1:
            for i, (pts, surface, clip) in enumerate(self.cols):
                prop_lib.add_col_hull(f"x{i}", pts, surface=surface, clip=clip)
            self.ncol += len(self.cols)


def atlas_board(i):
    """UV rect of horizontal direction board `i` (0..7) in signs_kanji.jpg."""
    x, y = (i % 2) * 256, (i // 2) * 64
    return (x / 512, 1 - (y + 64) / 512, (x + 256) / 512, 1 - y / 512)


def atlas_kanban(i):
    """UV rect of vertical shop sign `i` (0..7) in signs_kanji.jpg."""
    x = i * 64
    return (x / 512, 0.0, (x + 64) / 512, 0.5)
