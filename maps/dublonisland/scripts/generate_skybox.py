#!/usr/bin/env python3
"""Dublon Island 3D skybox vista: src/models/dublonisland/skybox_horizon.glb

Used by pack.toml [world.skybox_3d] (scale = 0.0625, world_origin = portal_origin = 0), so one
skybox unit = 16 world units and the playable +-32768 footprint maps to +-2048 here.

Contents (all visual-only, vertex coloured, 100% original procedural geometry):
  * Endless 360 deg horizon ocean ring at Z = 0 starting exactly on the square +-2048 cutout
    (the real [[world.water]] covers the playable +-32768 footprint) out to radius 28000
    (~448,000 world u), so the sea reaches the horizon from the beach AND from Mt. Tonomwan.
    Vertex colours (sRGB -> linear) calibrated so the ring renders exactly like the playable
    water's far field at the cutout (no tonal step), lightening into the #A8D8F5 horizon haze
    (= [world.skybox_3d.fog] colour) at the rim, turquoise #2BA6A8 reef flats around the
    distant islands. Normals are exactly +Z; planar UVs carry an embedded tileable ripple
    albedo + normal map (subtle swell / chop detail, sun glints) so the sea never reads flat.
  * Distant islands of Truk Lagoon: Eten (SE, flattened airfield island with runway),
    Moen/Weno (N, high volcanic), Fefan (W), Parem (NE, low) and far Tol (SW, tallest).
  * Fourth Fleet anchorage silhouettes (PALETTE naval greys): cruisers, a destroyer, Maru
    transports, one burning ship with a soft alpha-blended rising smoke column (crossed twisted
    billow ribbons + embedded procedural smoke texture, soot at the deck fading to alpha 0).

Authored in id Tech 3 Z-up skybox units; written as glTF Y-up via (x, y, z) -> (x, z, -y),
matching etgold-models' gltf_to_id_tech inverse (same as Blender export_yup=True).

Usage:  python3 -I scripts/generate_skybox.py
"""

from __future__ import annotations

import json
import math
import struct
from pathlib import Path

import io

import numpy as np
from PIL import Image

MAP_DIR = Path(__file__).resolve().parent.parent
OUT = MAP_DIR / "src" / "models" / "dublonisland" / "skybox_horizon.glb"

HOLE = 2048.0  # 32768 * 0.0625: the playable [[world.water]] edge in skybox units
R_OUT = 28000.0
RIPPLE_TILE = 96.0  # skybox units per ripple texture repeat (1536 world u)


def srgb_hex(h):
    """'#RRGGBB' -> linear RGB (glTF COLOR_0 is linear)."""
    c = np.array([int(h[i:i + 2], 16) for i in (1, 3, 5)], float) / 255.0
    return np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4)


# Ocean ALBEDO (vertex colour), calibrated against headless in-engine captures (2026-12-08,
# release client, reference/qa/preview_ingame_*.png): the portal sun + ambient render the vista
# at roughly 1.9x its linear albedo, and the playable [[world.water]] near the +-32768 edge reads
# as a Fresnel-lit slate teal (~#4A6E7E on screen, brightening toward the horizon). These
# albedos land the ring on that same on-screen colour at the cutout and then lighten it toward
# the haze, where [world.skybox_3d.fog] (#A3D6F5) takes over and blends into the #A8D8F5 sky band.
SHORE = srgb_hex("#1C3D48")  # == playable water's far-field slate teal on screen at the cutout
DEEP = srgb_hex("#274B58")  # open Pacific mid-field (grazing Fresnel already lightening it)
HAZE = srgb_hex("#788C9A")  # albedo that renders as the #A8D8F5-ish horizon haze before fog
REEF = srgb_hex("#2A5D5E")  # shallow coral lagoon turquoise around the distant islands

# Islands: name, centre (x, y), radii (rx, ry), rotation deg, peak height, profile power,
# seed, kind
ISLANDS = [
    ("eten", (5600, -6400), (1350, 560), 38, 34, 0.15, 11, "airfield"),
    ("moen", (-600, 9800), (3300, 2300), -12, 760, 1.35, 12, "volcanic"),
    ("fefan", (-9400, 1200), (2300, 2700), 15, 620, 1.3, 13, "volcanic"),
    ("parem", (7600, 6200), (900, 650), 25, 140, 1.0, 14, "low"),
    ("tol", (-11200, -8200), (2600, 2000), -30, 880, 1.4, 15, "volcanic"),
    ("uman", (1500, -11200), (1100, 900), 0, 360, 1.2, 16, "volcanic"),
]

# Ships: (x, y, heading_deg, length, kind)
SHIPS = [
    (3400, -3600, 60, 420, "cruiser"),
    (-2900, -3900, 15, 380, "cruiser"),
    (4300, -2000, 110, 260, "maru"),
    (2300, -4800, 80, 240, "maru_burning"),
    (-4200, -2600, 140, 250, "maru"),
    (-3500, 3800, 30, 230, "destroyer"),
    (5200, 3300, 170, 270, "maru"),
    (-5800, -5200, 95, 300, "maru"),
]


class Mesh:
    def __init__(self):
        self.p, self.c, self.i, self.uv = [], [], [], []
        self.up_normals = False

    def add(self, pts, cols, tris, uv=None, up_normals=False):
        base = sum(len(a) for a in self.p)
        self.p.append(np.asarray(pts, np.float32))
        self.c.append(np.asarray(cols, np.float32))
        self.i.append(np.asarray(tris, np.uint32) + base)
        if uv is not None:
            self.uv.append(np.asarray(uv, np.float32))
        self.up_normals = self.up_normals or up_normals

    def arrays(self):
        p = np.concatenate(self.p)
        c = np.concatenate(self.c)
        i = np.concatenate(self.i).reshape(-1)
        used, inv = np.unique(i, return_inverse=True)  # drop unreferenced vertices
        return p[used], c[used], inv.astype(np.uint32)

    def uv_array(self):
        if not self.uv:
            return None
        p = np.concatenate(self.p)
        uv = np.concatenate(self.uv)
        if len(uv) != len(p):
            return None
        i = np.concatenate(self.i).reshape(-1)
        used = np.unique(i)
        return uv[used]


def smoothstep(e0, e1, x):
    t = np.clip((x - e0) / (e1 - e0), 0, 1)
    return t * t * (3 - 2 * t)


def vnoise(x, y, seed, cell):
    rng = np.random.default_rng(seed)
    lat = rng.standard_normal((64, 64))
    gx, gy = x / cell, y / cell
    x0, y0 = np.floor(gx).astype(int), np.floor(gy).astype(int)
    fx, fy = gx - x0, gy - y0
    fx, fy = fx * fx * (3 - 2 * fx), fy * fy * (3 - 2 * fy)
    g = lambda a, b: lat[a % 64, b % 64]  # noqa: E731
    return (g(x0, y0) * (1 - fx) * (1 - fy) + g(x0 + 1, y0) * fx * (1 - fy)
            + g(x0, y0 + 1) * (1 - fx) * fy + g(x0 + 1, y0 + 1) * fx * fy)


def island_shape(x, y, isl):
    """Normalised radial distance (1 = shoreline) with noisy coast, in island space."""
    name, (cx, cy), (rx, ry), rot, peak, pw, seed, kind = isl
    a = math.radians(rot)
    dx, dy = x - cx, y - cy
    u = (dx * math.cos(a) + dy * math.sin(a)) / rx
    v = (-dx * math.sin(a) + dy * math.cos(a)) / ry
    r = np.hypot(u, v)
    ang = np.arctan2(v, u)
    wob = 0.16 * vnoise(np.cos(ang) * 3 + 10, np.sin(ang) * 3 + 10, seed, 1.0) + \
        0.07 * vnoise(np.cos(ang) * 9 + 20, np.sin(ang) * 9 + 20, seed + 1, 1.0)
    return r / (1.0 + wob), u, v


# --------------------------------------------------------------------------------------------
def build_ocean(m: Mesh):
    nseg, nring = 384, 96
    angs = np.linspace(0, 2 * math.pi, nseg, endpoint=False)
    # inner boundary: exactly the +-HOLE square (every square corner is a ring vertex)
    c, s = np.cos(angs), np.sin(angs)
    t_sq = HOLE / np.maximum(np.abs(c), np.abs(s))
    rings = []
    for k in range(nring):
        f = (k / (nring - 1)) ** 2.0
        rings.append(t_sq + (R_OUT - t_sq) * f)
    rings = np.array(rings)  # (nring, nseg)
    xs = rings * c[None, :]
    ys = rings * s[None, :]
    pts = np.stack([xs, ys, np.zeros_like(xs)], -1).reshape(-1, 3)
    # colour: tropical blue-teal at the map edge -> deep Pacific -> horizon haze
    rr = np.hypot(pts[:, 0], pts[:, 1])
    col = SHORE + (DEEP - SHORE) * smoothstep(2048, 7000, rr)[:, None]
    reef = np.zeros(len(pts))
    for isl in ISLANDS:
        d, _, _ = island_shape(pts[:, 0], pts[:, 1], isl)
        reef = np.maximum(reef, 1 - smoothstep(1.0, 1.45, d))
    col = col + (REEF - col) * (0.85 * reef)[:, None]
    col = col + (HAZE - col) * smoothstep(6000, R_OUT * 0.9, rr)[:, None] ** 1.3
    tris = []
    for k in range(nring - 1):
        for j in range(nseg):
            a = k * nseg + j
            b = k * nseg + (j + 1) % nseg
            cc = (k + 1) * nseg + (j + 1) % nseg
            d = (k + 1) * nseg + j
            # CCW seen from +Z (a -> d is radially outward, a -> b counter-clockwise), so the
            # single-sided sea faces UP; the old (a, b, cc) order faced down and was culled,
            # which is why the horizon read as a flat grey fog wall in-game.
            tris += [(a, cc, b), (a, d, cc)]
    uv = np.stack([pts[:, 0] / RIPPLE_TILE, -pts[:, 1] / RIPPLE_TILE], -1)
    m.add(pts, np.c_[col, np.ones(len(col))], tris, uv=uv, up_normals=True)


def ripple_textures(size=512, seed=4242):
    """Tileable (periodic FFT noise) wind-swell + chop height -> (albedo PNG, normal PNG)."""
    rng = np.random.default_rng(seed)
    fy = np.fft.fftfreq(size)[:, None] * size
    fx = np.fft.rfftfreq(size)[None, :] * size
    f = np.hypot(fx, fy)
    ang = np.arctan2(fy, fx)
    wind = 0.35 + 0.65 * np.cos(ang - 0.5) ** 2  # anisotropic: crests across the trade wind
    amp = np.where(f >= 2, wind / np.maximum(f, 1e-6) ** 1.45, 0.0) * np.exp(-(f / 90.0) ** 2)
    spec = amp * (rng.standard_normal(f.shape) + 1j * rng.standard_normal(f.shape))
    h = np.fft.irfft2(spec, s=(size, size))
    h = (h - h.mean()) / (np.abs(h).max() + 1e-9)
    dx = (np.roll(h, -1, 1) - np.roll(h, 1, 1)) * 0.5
    dy = (np.roll(h, 1, 0) - np.roll(h, -1, 0)) * 0.5
    k = 9.0
    n = np.stack([-dx * k, -dy * k, np.ones_like(h)], -1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    nrm = ((n * 0.5 + 0.5) * 255 + 0.5).astype(np.uint8)
    # albedo: near-white multiplier (vertex colour carries the hue): troughs slightly deeper,
    # crests slightly lighter / greener
    t = np.clip(0.5 + 0.5 * h, 0, 1)[..., None]
    alb = np.array([0.86, 0.88, 0.90]) * (1 - t) + np.array([1.0, 1.0, 0.98]) * t
    alb = (np.clip(alb, 0, 1) * 255 + 0.5).astype(np.uint8)

    def png(a):
        buf = io.BytesIO()
        Image.fromarray(a, "RGB").save(buf, "PNG", optimize=True)
        return buf.getvalue()

    return png(alb), png(nrm)


def build_island(m: Mesh, isl):
    name, (cx, cy), (rx, ry), rot, peak, pw, seed, kind = isl
    n = 72
    ext = max(rx, ry) * 1.5
    g = np.linspace(-ext, ext, n)
    X, Y = np.meshgrid(cx + g, cy + g)
    d, u, v = island_shape(X, Y, isl)
    if kind == "airfield":
        h = peak * smoothstep(1.02, 0.75, d) + 6 * vnoise(X / 300, Y / 300, seed, 1.0)
        h = np.where(d < 0.8, np.maximum(h, peak * 0.85), h)
    else:
        prof = np.clip(1 - d, 0, 1) ** pw
        ridge = 0.25 * np.abs(vnoise(X / 700, Y / 700, seed, 1.0)) + \
            0.12 * vnoise(X / 260, Y / 260, seed + 3, 1.0)
        h = peak * prof * (0.85 + ridge) + 18 * smoothstep(1.05, 0.9, d)
    h = np.where(d > 1.0, -30.0 * smoothstep(1.0, 1.15, d), h)
    # colours
    # PALETTE.md sec. 2-3 (sRGB -> linear; glTF COLOR_0 is linear, raw floats read ~4x too bright)
    jungle = srgb_hex("#345222")  # mid jungle canopy
    dark = srgb_hex("#243B1B")  # deep canopy on the high slopes
    rock = srgb_hex("#4A433C")  # volcanic basalt crowns
    sand = srgb_hex("#C9BEA0")  # muted coral sand beaches
    hn = np.clip(h / max(peak, 1), 0, 1)[..., None]
    col = jungle + (dark - jungle) * hn
    if kind == "volcanic":
        col = col + (rock - col) * smoothstep(0.65, 0.95, hn) * 0.7
    beach = (smoothstep(0.86, 0.97, d) * (d <= 1.02))[..., None]
    col = col + (sand - col) * beach
    if kind == "airfield":
        runway = (np.abs(v) < 0.18) & (np.abs(u) < 0.86)
        apron = (np.abs(v + 0.32) < 0.12) & (np.abs(u - 0.2) < 0.35)
        col = np.where((runway | apron)[..., None], srgb_hex("#8E887C"), col)
        col = np.where(((d < 0.95) & ~runway & ~apron)[..., None],
                       col * 0.85 + srgb_hex("#6B6450") * 0.15, col)
    pts = np.stack([X, Y, h], -1).reshape(-1, 3)
    cols = np.c_[col.reshape(-1, 3), np.ones(n * n)]
    tris = []
    hh = h.reshape(-1)
    for r in range(n - 1):
        for c in range(n - 1):
            a, b, cc, dd = r * n + c, r * n + c + 1, (r + 1) * n + c + 1, (r + 1) * n + c
            if max(hh[a], hh[b], hh[cc], hh[dd]) < -1.0:
                continue
            tris += [(a, b, cc), (a, cc, dd)]
    m.add(pts, cols, tris)


def box(m: Mesh, cx, cy, z0, lx, ly, lz, heading, col, taper=0.0):
    """Oriented box (heading in degrees) from z0 to z0 + lz; optional top taper."""
    a = math.radians(heading)
    ca, sa = math.cos(a), math.sin(a)
    corners = []
    for zz, k in ((z0, 1.0), (z0 + lz, 1.0 - taper)):
        for sx, sy in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
            x, y = sx * lx / 2 * k, sy * ly / 2 * k
            corners.append((cx + x * ca - y * sa, cy + x * sa + y * ca, zz))
    faces = [(0, 3, 2), (0, 2, 1), (4, 5, 6), (4, 6, 7), (0, 1, 5), (0, 5, 4), (1, 2, 6),
             (1, 6, 5), (2, 3, 7), (2, 7, 6), (3, 0, 4), (3, 4, 7)]
    m.add(corners, [tuple(col) + (1.0,)] * 8, faces)


def hull(m: Mesh, cx, cy, heading, length, beam, freeboard, col):
    """Pointed-bow hull prism (bow toward +heading)."""
    a = math.radians(heading)
    ca, sa = math.cos(a), math.sin(a)
    prof = [(-0.5, 0.42), (-0.35, 0.5), (0.2, 0.5), (0.38, 0.32), (0.5, 0.0)]
    outline = [(x * length, y * beam) for x, y in prof] + \
        [(x * length, -y * beam) for x, y in reversed(prof[:-1])]
    pts = []
    for z in (-2.0, freeboard):
        for x, y in outline:
            pts.append((cx + x * ca - y * sa, cy + x * sa + y * ca, z))
    n = len(outline)
    tris = []
    for k in range(n):
        a0, a1 = k, (k + 1) % n
        tris += [(a0, a1, a1 + n), (a0, a1 + n, a0 + n)]
    for k in range(1, n - 1):  # deck (fan)
        tris.append((n, n + k + 1, n + k))
    m.add(pts, [tuple(col) + (1.0,)] * len(pts), tris)


def build_ship(m: Mesh, x, y, hd, L, kind, smoke=None):
    grey = srgb_hex("#4A5056")  # weathered IJN naval grey
    dark = srgb_hex("#32363A")  # funnels, masts, barrels
    rust = srgb_hex("#5A4232")  # rust-streaked Maru hull paint
    a = math.radians(hd)
    fx, fy = math.cos(a), math.sin(a)

    def at(t):  # point along the keel, t in [-0.5, 0.5]
        return x + fx * t * L, y + fy * t * L

    if kind in ("cruiser", "destroyer"):
        beam = L * (0.10 if kind == "cruiser" else 0.09)
        hull(m, x, y, hd, L, beam, L * 0.035, grey)
        box(m, *at(0.12), L * 0.035, L * 0.14, beam * 1.1, L * 0.07, hd, grey * 0.95, 0.15)
        box(m, *at(0.12), L * 0.105, L * 0.05, beam * 0.6, L * 0.09, hd, grey * 0.9, 0.3)
        box(m, *at(0.0), L * 0.035, L * 0.04, beam * 0.35, L * 0.11, hd, dark, 0.1)  # funnel
        box(m, *at(-0.07), L * 0.035, L * 0.035, beam * 0.3, L * 0.09, hd, dark, 0.1)
        for t in (0.32, 0.24, -0.22, -0.32):  # turrets + barrels
            box(m, *at(t), L * 0.035, L * 0.06, beam * 0.55, L * 0.03, hd, grey * 0.85)
            box(m, *at(t + (0.06 if t > 0 else -0.06)), L * 0.05, L * 0.07, beam * 0.08,
                L * 0.008, hd, dark)
        box(m, *at(0.1), L * 0.19, L * 0.008, L * 0.008, L * 0.12, hd, dark)  # mast
    else:
        beam = L * 0.13
        col = grey * 0.8 + rust * 0.2
        hull(m, x, y, hd, L, beam, L * 0.05, col)
        box(m, *at(-0.28), L * 0.05, L * 0.16, beam * 0.95, L * 0.07, hd, col * 1.15, 0.1)
        box(m, *at(-0.28), L * 0.12, L * 0.045, beam * 0.3, L * 0.08, hd, dark, 0.05)
        for t in (0.22, 0.05, -0.1):  # cargo kingposts / derricks
            box(m, *at(t), L * 0.05, L * 0.012, L * 0.012, L * 0.13, hd, dark)
        box(m, *at(0.35), L * 0.05, L * 0.1, beam * 0.9, L * 0.03, hd, col)
    if kind == "maru_burning":
        px, py = at(-0.05)
        if smoke is not None:  # alpha-blended rising smoke (separate primitive, see smoke_column)
            smoke_column(smoke, px, py, L * 0.02, height=L * 3.0, w0=L * 0.24, w1=L * 2.0,
                         drift=(L * 0.55, L * 0.18), ribbons=4)
        box(m, *at(-0.05), L * 0.03, L * 0.2, beam * 0.9, L * 0.03, hd,
            srgb_hex("#B0521C"))  # fire glow on deck


def smoke_column(m: Mesh, x, y, z0, height, w0, w1, drift, ribbons=5, segs=14):
    """Distant battle smoke: crossed, slightly twisted vertical billow ribbons (alpha-blended,
    double-sided) following a downwind-leaning path. u spans the ribbon width (two texture
    variants side by side); the deck samples the soot at the image bottom, the dissipated top
    samples the image top (glTF UV origin is the top-left corner)."""
    for k in range(ribbons):
        az0 = math.pi * k / ribbons + 0.3
        u0 = 0.0 if k % 2 == 0 else 0.5
        off = np.array([math.cos(az0 * 3.1), math.sin(az0 * 2.3), 0.0]) * w0 * 0.25
        pts, uvs, tris = [], [], []
        for j in range(segs + 1):
            t = j / segs
            c = np.array([x + drift[0] * t ** 1.6, y + drift[1] * t ** 1.6, z0 + height * t]) + off * t
            w = w0 + (w1 - w0) * t ** 0.85
            az = az0 + 0.6 * t  # gentle twist so the column never reads as flat cards
            side = np.array([math.cos(az), math.sin(az), 0.0]) * w * 0.5
            pts += [c - side, c + side]
            uvs += [(u0 + 0.01, 1.0 - t), (u0 + 0.49, 1.0 - t)]  # glTF v=0 is the image TOP
        for j in range(segs):
            a, b, cc, d = 2 * j, 2 * j + 1, 2 * j + 3, 2 * j + 2
            tris += [(a, b, cc), (a, cc, d)]
        # up-facing normals: the sun / ambient light the soft column evenly from every side
        # instead of shading the crossed vertical cards dark
        m.add(pts, [(1.0, 1.0, 1.0, 1.0)] * len(pts), tris, uv=uvs, up_normals=True)


def smoke_texture(w=512, h=1024, seed=777):
    """Two 256 x 1024 billowy smoke variants (side by side). Each column is built from ~90
    overlapping soft gaussian puffs that grow and spread with height along a meandering
    downwind path: thick oily black soot at the burning deck (bottom), lit ash-grey billows
    higher up, fading smoothly to alpha 0 at the top and sides (RGB defined everywhere)."""
    from scipy import ndimage
    rng = np.random.default_rng(seed)
    out = np.zeros((h, w, 4))
    W = w // 2
    yy, xx = np.mgrid[0:h, 0:W].astype(float)
    for v in range(2):
        dens = np.zeros((h, W))
        for k in range(90):
            t = (k + rng.uniform(0, 1)) / 90.0  # 0 = deck (bottom row), 1 = top
            cy = (h - 8) - t * (h - 60)
            cx = W / 2 + 22 * math.sin(t * 4.2 + v * 1.7) * t + rng.normal(0, 6 + 18 * t)
            r = 10 + 38 * t ** 0.8 * rng.uniform(0.7, 1.15)
            amp = rng.uniform(0.5, 1.0) * (1.5 - 0.95 * t)
            dens += amp * np.exp(-((xx - cx) ** 2 + ((yy - cy) * 1.1) ** 2) / (2 * r * r))
        dens += 0.18 * ndimage.gaussian_filter(rng.standard_normal((h, W)), 3) * (dens > 0.05)
        t_row = 1.0 - yy / h
        alpha = 1.0 - np.exp(-np.clip(dens, 0, None) * 1.9)
        alpha *= np.clip(t_row / 0.015, 0, 1) * np.clip((1.0 - t_row) / 0.7, 0, 1) ** 1.8
        alpha *= 0.62 - 0.22 * t_row  # each of the crossed ribbons stays translucent
        # soft side / top margins -> exactly 0 at the card edges
        ex = np.clip(np.minimum(xx, W - 1 - xx) / 48.0, 0, 1)
        edge = ex * ex * (3 - 2 * ex)
        alpha *= edge
        alpha[:4, :] = 0.0
        # self-shadowing: density toward the sun (up-left) darkens the underside of billows
        sh = ndimage.shift(dens, (10, 8), order=1, mode="nearest")
        lit = np.clip(0.75 - (sh - dens) * 1.6, 0.0, 1.0)
        soot = srgb_hex("#3A3634")
        ash = srgb_hex("#A6A49F")
        hi = srgb_hex("#DAD8D2")
        k = np.clip(t_row ** 0.55, 0, 1)[..., None]
        col = soot * (1 - k) + ash * k
        col = col * (0.75 + 0.25 * lit[..., None]) + (hi - col) * (lit[..., None] * 0.45 * k)
        out[:, v * W:(v + 1) * W, :3] = col
        out[:, v * W:(v + 1) * W, 3] = alpha
    rgb = np.where(out[..., :3] <= 0.0031308, out[..., :3] * 12.92,
                   1.055 * np.power(np.clip(out[..., :3], 0, 1), 1 / 2.4) - 0.055)
    img = np.concatenate([rgb, out[..., 3:4]], -1)
    buf = io.BytesIO()
    Image.fromarray((np.clip(img, 0, 1) * 255 + 0.5).astype(np.uint8), "RGBA").save(buf, "PNG",
                                                                                   optimize=True)
    return buf.getvalue()


# --------------------------------------------------------------------------------------------
def to_gltf_space(p):
    return np.stack([p[:, 0], p[:, 2], -p[:, 1]], -1).astype(np.float32)


def vertex_normals(p, idx):
    n = np.zeros_like(p)
    tri = idx.reshape(-1, 3)
    fn = np.cross(p[tri[:, 1]] - p[tri[:, 0]], p[tri[:, 2]] - p[tri[:, 0]])
    for k in range(3):
        np.add.at(n, tri[:, k], fn)
    ln = np.linalg.norm(n, axis=1, keepdims=True)
    n = np.where(ln > 1e-12, n / np.maximum(ln, 1e-12), np.array([0, 1, 0], np.float32))
    return n.astype(np.float32)


def write_glb(meshes, path):
    """meshes = [(name, Mesh, material_index)], materials fixed below."""
    bin_chunks = []
    accessors, views, gmeshes, nodes = [], [], [], []
    offset = 0

    def push(arr, target, comp, typ, minmax=False):
        nonlocal offset
        data = arr.tobytes()
        pad = (-len(data)) % 4
        views.append(dict(buffer=0, byteOffset=offset, byteLength=len(data), target=target))
        bin_chunks.append(data + b"\0" * pad)
        acc = dict(bufferView=len(views) - 1, componentType=comp, count=int(arr.shape[0]),
                   type=typ)
        if minmax:
            acc["min"] = arr.min(axis=0).tolist()
            acc["max"] = arr.max(axis=0).tolist()
        accessors.append(acc)
        offset += len(data) + pad
        return len(accessors) - 1

    def push_image(data):
        nonlocal offset
        pad = (-len(data)) % 4
        views.append(dict(buffer=0, byteOffset=offset, byteLength=len(data)))
        bin_chunks.append(data + b"\0" * pad)
        offset += len(data) + pad
        return len(views) - 1

    for name, mesh, mat in meshes:
        p, c, i = mesh.arrays()
        gp = to_gltf_space(p)
        if mesh.up_normals:  # flat sea: every normal exactly +Z (glTF +Y)
            nrm = np.tile(np.array([0.0, 1.0, 0.0], np.float32), (len(gp), 1))
        else:
            nrm = vertex_normals(gp, i)
        ap = push(gp, 34962, 5126, "VEC3", True)
        an = push(nrm, 34962, 5126, "VEC3")
        c16 = np.clip(np.round(c * 65535), 0, 65535).astype(np.uint16)  # 16-bit: no banding
        ac = push(c16, 34962, 5123, "VEC4")
        accessors[ac]["normalized"] = True
        attrs = dict(POSITION=ap, NORMAL=an, COLOR_0=ac)
        uv = mesh.uv_array()
        if uv is not None:
            attrs["TEXCOORD_0"] = push(uv, 34962, 5126, "VEC2")
        ai = push(i.astype(np.uint32), 34963, 5125, "SCALAR")
        gmeshes.append(dict(name=name, primitives=[dict(
            attributes=attrs, indices=ai, material=mat)]))
        nodes.append(dict(name=name, mesh=len(gmeshes) - 1))
    alb_png, nrm_png = ripple_textures()
    images = [dict(name="dublon_sky_ocean_ripple", bufferView=push_image(alb_png),
                   mimeType="image/png"),
              dict(name="dublon_sky_ocean_ripple_n", bufferView=push_image(nrm_png),
                   mimeType="image/png"),
              dict(name="dublon_sky_smoke", bufferView=push_image(smoke_texture()),
                   mimeType="image/png")]
    samplers = [dict(magFilter=9729, minFilter=9987, wrapS=10497, wrapT=10497),
                dict(magFilter=9729, minFilter=9987, wrapS=33071, wrapT=33071)]
    textures = [dict(sampler=0, source=0), dict(sampler=0, source=1), dict(sampler=1, source=2)]
    materials = [
        dict(name="dublon_sky_ocean",
             normalTexture=dict(index=1, scale=0.4),
             pbrMetallicRoughness=dict(
                 baseColorFactor=[1, 1, 1, 1], baseColorTexture=dict(index=0),
                 metallicFactor=0.0, roughnessFactor=0.42)),
        dict(name="dublon_sky_land", pbrMetallicRoughness=dict(
            baseColorFactor=[1, 1, 1, 1], metallicFactor=0.0, roughnessFactor=0.95)),
        dict(name="dublon_sky_ships", doubleSided=True, pbrMetallicRoughness=dict(
            baseColorFactor=[1, 1, 1, 1], metallicFactor=0.0, roughnessFactor=0.75)),
        dict(name="dublon_sky_smoke", doubleSided=True, alphaMode="BLEND",
             pbrMetallicRoughness=dict(baseColorFactor=[1, 1, 1, 1],
                                       baseColorTexture=dict(index=2),
                                       metallicFactor=0.0, roughnessFactor=1.0)),
    ]
    binary = b"".join(bin_chunks)
    gltf = dict(asset=dict(version="2.0", generator="dublonisland generate_skybox.py"),
                scene=0, scenes=[dict(name="dublon_skybox_horizon",
                                      nodes=list(range(len(nodes))))],
                nodes=nodes, meshes=gmeshes, materials=materials, images=images,
                samplers=samplers, textures=textures, accessors=accessors,
                bufferViews=views, buffers=[dict(byteLength=len(binary))])
    js = json.dumps(gltf, separators=(",", ":")).encode()
    js += b" " * ((-len(js)) % 4)
    total = 12 + 8 + len(js) + 8 + len(binary)
    with open(path, "wb") as f:
        f.write(struct.pack("<4sII", b"glTF", 2, total))
        f.write(struct.pack("<I4s", len(js), b"JSON") + js)
        f.write(struct.pack("<I4s", len(binary), b"BIN\0") + binary)
    return total


def main():
    OUT.parent.mkdir(parents=True, exist_ok=True)
    ocean, land, ships, smoke = Mesh(), Mesh(), Mesh(), Mesh()
    build_ocean(ocean)
    for isl in ISLANDS:
        build_island(land, isl)
    for s in SHIPS:
        build_ship(ships, *s, smoke=smoke)
    size = write_glb([("horizon_ocean", ocean, 0), ("lagoon_islands", land, 1),
                      ("fourth_fleet_anchorage", ships, 2), ("burning_ship_smoke", smoke, 3)],
                     OUT)
    p, _, i = ocean.arrays()
    tri = i.reshape(-1, 3)
    fz = np.cross(p[tri[:, 1]] - p[tri[:, 0]], p[tri[:, 2]] - p[tri[:, 0]])[:, 2]
    assert (fz > 0).all(), "horizon ocean triangles must face +Z"
    for nm, m in (("ocean", ocean), ("islands", land), ("ships", ships), ("smoke", smoke)):
        p, _, i = m.arrays()
        print(f"  {nm}: {len(p)} verts, {len(i)//3} tris")
    print(f"wrote {OUT} ({size/1024:.0f} KiB)")


if __name__ == "__main__":
    main()
