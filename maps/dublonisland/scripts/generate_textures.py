#!/usr/bin/env python3
"""Dublon Island original terrain materials, GPU grass cards and lagoon water.

100% procedural / original — no stock or third-party pixels. Outputs under
src/textures/dublonisland/:

  {coral_sand,tropical_jungle,volcanic_basalt,laterite_mud}_{albedo,normal,orm}.png  (1024^2)
      from original agy-generated top-down ground photos (reference/texture_sources/), made
      exactly seamless, low-frequency flattened and graded to PALETTE.md sec. 2; ORM = R ambient
      occlusion, G roughness, B metallic (0), normals in glTF/OpenGL convention
      (+X right, +Y up the image, +Z out).
  sky_env/sky_{rt,bk,lf,ft,up,dn}.png (1024^2 RGB) + sky_env/clouds.png (1024^2 RGBA seamless):
      sunny tropical sky (PALETTE.md sec. 1) evaluated per view direction in the ETGold farbox
      orientation (zero seams by construction), sun glow aligned with pack.toml [world.sun].
  grass_{sword_fern,coastal_sedge,broadleaf,mangrove_reeds}.png  (512^2 RGBA alpha cards;
      root at the bottom edge, colours bled under transparent texels so mips don't fringe;
      light, fairly neutral greens because [[world.grass]] tint_base/tint_tip multiply them)
  lagoon_water.png (1024^2 RGBA, seamless) + src/scripts/dublonisland_water.shader

Usage:  python3 -I scripts/generate_textures.py [terrain] [grass] [sky] [water] [qa]   (default: all)
        QA contact sheets go to reference/qa/preview_*.png (gitignored).
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter
from scipy import ndimage

MAP_DIR = Path(__file__).resolve().parent.parent
TEX_DIR = MAP_DIR / "src" / "textures" / "dublonisland"
SHADER_DIR = MAP_DIR / "src" / "scripts"
S = 1024


# --------------------------------------------------------------------------------------------
# Periodic noise primitives
# --------------------------------------------------------------------------------------------
def spectral(size, seed, beta=2.0, fmin=1.0, fmax=None):
    """Seamless fractal noise via inverse FFT of a power-law spectrum, normalised to [-1, 1]."""
    rng = np.random.default_rng(seed)
    fy = np.fft.fftfreq(size)[:, None] * size
    fx = np.fft.rfftfreq(size)[None, :] * size
    f = np.sqrt(fx * fx + fy * fy)
    amp = np.where(f >= fmin, 1.0 / np.maximum(f, 1e-6) ** (beta / 2.0), 0.0)
    if fmax:
        amp *= np.exp(-(f / fmax) ** 2)
    spec = amp * (rng.standard_normal(f.shape) + 1j * rng.standard_normal(f.shape))
    out = np.fft.irfft2(spec, s=(size, size))
    out -= out.mean()
    return out / (np.abs(out).max() + 1e-9)


def worley(size, cells, seed, jitter=0.9):
    """Periodic Worley noise. Returns F1, F2 (in cell units) and the nearest cell id."""
    rng = np.random.default_rng(seed)
    pts = 0.5 + (rng.random((cells, cells, 2)) - 0.5) * jitter
    ys, xs = np.mgrid[0:size, 0:size] / size * cells
    cy, cx = np.floor(ys).astype(int), np.floor(xs).astype(int)
    f1 = np.full((size, size), 9.0)
    f2 = np.full((size, size), 9.0)
    cid = np.zeros((size, size), int)
    for oy in (-1, 0, 1):
        for ox in (-1, 0, 1):
            ny, nx = cy + oy, cx + ox
            wy, wx = ny % cells, nx % cells
            py = ny + pts[wy, wx, 0]
            px = nx + pts[wy, wx, 1]
            d = np.hypot(ys - py, xs - px)
            new_f1 = d < f1
            f2 = np.where(new_f1, f1, np.minimum(f2, d))
            cid = np.where(new_f1, wy * cells + wx, cid)
            f1 = np.where(new_f1, d, f1)
    return f1, f2, cid


def h01(ids, salt=0):
    """Stable per-cell hash in [0, 1) (avoids id % k striping on the cell grid)."""
    x = (np.asarray(ids, np.uint64) * np.uint64(2654435761) + np.uint64(salt * 97 + 12345))
    x ^= x >> np.uint64(15)
    x *= np.uint64(2246822519)
    x ^= x >> np.uint64(13)
    return (x % np.uint64(1 << 20)).astype(float) / float(1 << 20)


def warp(img, dx, dy):
    size = img.shape[0]
    ys, xs = np.mgrid[0:size, 0:size].astype(float)
    return ndimage.map_coordinates(img, [ys + dy, xs + dx], order=1, mode="wrap")


def blur_wrap(img, sigma):
    return ndimage.gaussian_filter(img, sigma, mode="wrap")


def norm01(a):
    a = a - a.min()
    return a / (a.max() + 1e-9)


def ramp(t, stops):
    """Colour ramp: stops = [(t, (r, g, b)), ...] with sRGB 0..255 colours."""
    t = np.clip(t, 0, 1)
    ts = np.array([s[0] for s in stops])
    out = np.zeros(t.shape + (3,))
    for c in range(3):
        out[..., c] = np.interp(t, ts, [s[1][c] for s in stops])
    return out


def normal_from_height(h, strength):
    dx = (np.roll(h, -1, axis=1) - np.roll(h, 1, axis=1)) * 0.5
    dy = (np.roll(h, 1, axis=0) - np.roll(h, -1, axis=0)) * 0.5  # +Y = up the image
    n = np.stack([-dx * strength, -dy * strength, np.ones_like(h)], axis=-1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    return ((n * 0.5 + 0.5) * 255.0 + 0.5).astype(np.uint8)


def ao_from_height(h, radius, power=1.0):
    cav = h - blur_wrap(h, radius)
    ao = np.clip(1.0 + cav * 2.2, 0.0, 1.0) ** power
    return ao


def save_rgb(arr, name):
    Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8), "RGB").save(TEX_DIR / name,
                                                                        optimize=True)


def save_set(name, albedo, height, nstrength, rough, ao):
    save_rgb(albedo, f"{name}_albedo.png")
    Image.fromarray(normal_from_height(height, nstrength), "RGB").save(
        TEX_DIR / f"{name}_normal.png", optimize=True)
    orm = np.stack([ao * 255, np.clip(rough, 0.04, 1.0) * 255, np.zeros_like(ao)], -1)
    save_rgb(orm, f"{name}_orm.png")
    print(f"  {name}: albedo mean {albedo.reshape(-1, 3).mean(0).round(1)}")


def periodic_stamp(draw_fn, size, items):
    """Call draw_fn(offset_x, offset_y, item) for every wrap copy that touches the canvas."""
    for it in items:
        x, y, rad = it["x"], it["y"], it["rad"]
        for ox in (-size, 0, size):
            for oy in (-size, 0, size):
                if -rad <= x + ox <= size + rad and -rad <= y + oy <= size + rad:
                    draw_fn(ox, oy, it)


# --------------------------------------------------------------------------------------------
# Terrain materials
# --------------------------------------------------------------------------------------------
def coral_sand():
    rng = np.random.default_rng(1001)
    macro = spectral(S, 1, beta=2.4, fmin=2, fmax=24)
    grain = spectral(S, 2, beta=0.6, fmin=60)
    mid = spectral(S, 3, beta=1.6, fmin=8, fmax=120)
    # wind / tide ripples: periodic sinusoid along a warped coordinate
    xs = np.mgrid[0:S, 0:S][1] / S
    wv = spectral(S, 4, beta=3.0, fmin=1, fmax=6)
    ripple = np.sin(2 * np.pi * (14 * xs + 1.6 * wv + 0.6 * spectral(S, 5, 2.5, 2, 10)))
    ripple = ripple * (0.5 + 0.5 * spectral(S, 6, 2.5, 1, 6))
    # coral & shell fragments
    f1, f2, cid = worley(S, 56, 7)
    frag_r = 0.18 + 0.22 * h01(cid, 1)
    frag = smooth_cell(f1, frag_r) * (h01(cid, 2) < 0.45)
    f1b, _, cidb = worley(S, 22, 8)
    big = smooth_cell(f1b, 0.12 + 0.1 * h01(cidb, 3)) * (h01(cidb, 4) < 0.2)
    height = 0.35 * macro + 0.18 * ripple + 0.10 * grain + 0.12 * mid + 0.5 * frag + 0.7 * big
    tone = norm01(0.55 * macro + 0.25 * mid + 0.15 * grain + 0.25 * frag)
    albedo = ramp(tone, [(0.0, (176, 160, 128)), (0.35, (204, 190, 156)), (0.65, (222, 210, 178)),
                         (1.0, (238, 230, 205))])
    # pinkish / grey coral bits & darker shell flecks
    tint = h01(cid, 5)
    pink = np.array([228, 196, 186])
    grey = np.array([160, 156, 148])
    albedo = np.where((frag > 0.2)[..., None] & (tint > 0.75)[..., None],
                      albedo * 0.5 + pink * 0.5, albedo)
    albedo = np.where((frag > 0.2)[..., None] & (tint < 0.12)[..., None],
                      albedo * 0.45 + grey * 0.55, albedo)
    albedo = np.where((big > 0.25)[..., None], albedo * 0.6 + np.array([240, 236, 224]) * 0.4,
                      albedo)
    albedo *= (0.93 + 0.07 * grain)[..., None]
    ao = ao_from_height(height, 3.0, 1.4)
    albedo *= (0.82 + 0.18 * ao)[..., None]
    rough = 0.9 + 0.06 * grain - 0.08 * big
    save_set("coral_sand", albedo, height * 12.0, 1.0, rough, 0.55 + 0.45 * ao)


def smooth_cell(f1, r):
    return np.clip(1.0 - f1 / r, 0, 1) ** 0.6


def tropical_jungle():
    rng = np.random.default_rng(2002)
    macro = spectral(S, 21, beta=2.6, fmin=2, fmax=20)
    moss = spectral(S, 22, beta=1.2, fmin=20)
    clump = spectral(S, 23, beta=1.8, fmin=6, fmax=90)
    tone = norm01(0.5 * macro + 0.35 * clump + 0.25 * moss)
    base = ramp(tone, [(0.0, (34, 46, 20)), (0.35, (52, 70, 28)), (0.6, (70, 90, 36)),
                       (0.85, (92, 104, 46)), (1.0, (110, 112, 58))])
    height = 0.4 * clump + 0.2 * moss + 0.2 * macro

    # Leaf litter: painted on a 2x supersampled periodic canvas.
    SS = S * 2
    col = Image.new("RGBA", (SS, SS), (0, 0, 0, 0))
    hgt = Image.new("L", (SS, SS), 0)
    dc, dh = ImageDraw.Draw(col), ImageDraw.Draw(hgt)
    leaves = []
    palette = [(96, 72, 34), (120, 92, 44), (74, 58, 30), (88, 96, 40), (62, 78, 30),
               (140, 108, 56), (104, 60, 32)]
    for i in range(1500):
        leaves.append(dict(x=rng.random() * SS, y=rng.random() * SS, rad=rng.uniform(14, 44),
                           a=rng.random() * math.pi, w=rng.uniform(0.28, 0.45),
                           c=palette[rng.integers(len(palette))], hv=int(rng.uniform(120, 255)),
                           shade=rng.uniform(0.75, 1.1)))

    def draw_leaf(ox, oy, lf):
        x, y, r, a, w = lf["x"] + ox, lf["y"] + oy, lf["rad"], lf["a"], lf["w"]
        pts = []
        for k in range(14):
            t = k / 13.0
            along = (t - 0.5) * 2 * r
            half = math.sin(math.pi * t) * r * w * (1.0 - 0.3 * t)
            pts.append((along, half))
        poly = pts + [(p[0], -p[1]) for p in reversed(pts)]
        ca, sa = math.cos(a), math.sin(a)
        poly = [(x + px * ca - py * sa, y + px * sa + py * ca) for px, py in poly]
        c = tuple(int(min(255, v * lf["shade"])) for v in lf["c"])
        dc.polygon(poly, fill=c + (255,))
        dh.polygon(poly, fill=lf["hv"])
        # midrib
        dc.line([(x - r * ca, y - r * sa), (x + r * ca, y + r * sa)],
                fill=tuple(int(v * 0.75) for v in c) + (255,), width=2)

    periodic_stamp(draw_leaf, SS, leaves)
    colr = np.asarray(col.resize((S, S), Image.LANCZOS)).astype(float)
    hl = np.asarray(hgt.resize((S, S), Image.LANCZOS)).astype(float) / 255.0
    la = colr[..., 3:4] / 255.0
    # litter is patchy: denser in hollows, sparse on mossy humps
    litter_mask = np.clip(0.55 - 0.9 * clump + 0.25 * macro, 0, 1)[..., None]
    k = la * litter_mask
    albedo = base * (1 - k) + colr[..., :3] * k
    height = height + hl * litter_mask[..., 0] * 0.8
    # tiny grass/moss tufts as bright specks
    f1, _, cid = worley(S, 90, 24)
    tuft = smooth_cell(f1, 0.22) * (h01(cid, 6) < 0.33)
    albedo = albedo * (1 - 0.35 * tuft[..., None]) + np.array([96, 128, 46]) * 0.35 * tuft[..., None]
    height += 0.25 * tuft
    ao = ao_from_height(height, 4.0, 1.3)
    albedo *= (0.72 + 0.28 * ao)[..., None]
    rough = 0.84 - 0.18 * k[..., 0] + 0.05 * moss
    save_set("tropical_jungle", albedo, height * 10.0, 1.0, rough, 0.5 + 0.5 * ao)


def volcanic_basalt():
    """Fractured, weathered volcanic basalt: two scales of warped joints that fade in and
    out, blocky facet relief, vesicles, rust staining, moss in the joints, wet sheen."""
    dxw = spectral(S, 31, beta=2.4, fmin=2, fmax=18) * 46
    dyw = spectral(S, 32, beta=2.4, fmin=2, fmax=18) * 46
    f1, f2, cid = worley(S, 6, 33, jitter=0.85)
    f1s, f2s, cids = worley(S, 17, 47, jitter=0.9)
    e1 = warp(f2 - f1, dxw, dyw)
    e2 = warp(f2s - f1s, dxw * 0.7, dyw * 0.7)
    c1 = warp(cid.astype(float), dxw, dyw)
    c2 = warp(cids.astype(float), dxw * 0.7, dyw * 0.7)
    vis1 = np.clip(0.55 + spectral(S, 48, 2.2, 2, 14) * 1.2, 0, 1)
    vis2 = np.clip(0.25 + spectral(S, 49, 2.2, 2, 14) * 1.2, 0, 1)
    crack = np.maximum((1.0 - smoothstep_np(0.0, 0.06, e1)) * vis1,
                       0.6 * (1.0 - smoothstep_np(0.0, 0.05, e2)) * vis2)
    facet = 0.5 * h01(np.round(c1).astype(np.int64), 12) + 0.3 * h01(np.round(c2).astype(np.int64), 13)
    facet = blur_wrap(facet, 2.0)
    rough_s = spectral(S, 34, beta=1.1, fmin=24)
    pits_f1, _, pid = worley(S, 140, 35)
    pits = smooth_cell(pits_f1, 0.28) * (h01(pid, 14) < 0.25)
    fract = spectral(S, 36, beta=1.8, fmin=4, fmax=220)
    strata = np.sin(2 * np.pi * (5 * np.mgrid[0:S, 0:S][0] / S + 0.8 * spectral(S, 50, 2.6, 1, 6)))
    height = 0.55 * facet - 0.9 * crack + 0.16 * rough_s + 0.35 * fract + 0.08 * strata - 0.3 * pits
    height = blur_wrap(height, 0.7)
    tone = norm01(0.5 * fract + 0.25 * rough_s + 0.45 * facet + 0.1 * strata)
    albedo = ramp(tone, [(0.0, (30, 28, 27)), (0.4, (46, 42, 38)), (0.7, (60, 54, 48)),
                         (1.0, (82, 74, 64))])
    rust = np.clip(spectral(S, 37, beta=2.2, fmin=3, fmax=40) * 1.6, 0, 1)[..., None]
    albedo = albedo * (1 - 0.35 * rust) + np.array([92, 62, 40]) * 0.35 * rust
    moss_n = np.clip(0.4 + spectral(S, 38, beta=1.6, fmin=4, fmax=80), 0, 1)
    moss = np.clip(blur_wrap(crack, 3.0) * 1.6, 0, 1) * moss_n
    moss = np.maximum(moss, np.clip(spectral(S, 39, 2.4, 2, 12) * 1.4 - 0.55, 0, 1) * 0.8)
    albedo = albedo * (1 - moss[..., None]) + ramp(moss_n, [(0, (40, 58, 24)),
                                                            (1, (70, 88, 34))]) * moss[..., None]
    albedo *= (1 - 0.5 * crack)[..., None]
    albedo *= (1 - 0.4 * pits)[..., None]
    ao = ao_from_height(height, 5.0, 1.6)
    albedo *= (0.7 + 0.3 * ao)[..., None]
    wet = np.clip(0.5 + spectral(S, 40, 2.5, 2, 10), 0, 1)
    rough = 0.72 - 0.22 * wet + 0.2 * moss + 0.06 * rough_s
    save_set("volcanic_basalt", albedo, height * 8.0, 1.0, rough, 0.45 + 0.55 * ao)


def smoothstep_np(e0, e1, x):
    t = np.clip((x - e0) / (e1 - e0), 0, 1)
    return t * t * (3 - 2 * t)


# --------------------------------------------------------------------------------------------
# Photographic terrain sets (agy image-generator sources -> seamless PBR)
# --------------------------------------------------------------------------------------------
# Original 1024^2 top-down ground photos generated with the `agy` CLI image generator for this
# map (no stock / third-party pixels) live in reference/texture_sources/<name>_source.jpg.
# They are made exactly periodic with a contrast-preserving offset blend, low-frequency
# lighting is flattened (so no macro blotch repeats across a slope), the colours are graded to
# PALETTE.md sec. 2, and height / normal / ORM are derived from the albedo.
SRC_DIR = MAP_DIR / "reference" / "texture_sources"

# name: (palette mean sRGB, low-frequency flatten amount, normal strength, roughness base,
#        roughness from darkness, AO strength, per-texel HSV saturation cap)
PHOTO_SETS = {
    # muted damp volcanic earth / compacted clay roadbed (#7A5638 -> #5E422B), never orange
    "laterite_mud": ((101, 76, 53), 0.9, 2.4, 0.88, -0.22, 0.55, 0.50),
    # dark damp olive-moss jungle floor (#3A4E26 -> #2B3D1C, soil, fallen leaves)
    "tropical_jungle": ((52, 65, 33), 0.85, 2.8, 0.86, -0.10, 0.6, 0.52),
    # sun-bleached crushed coral sand with wind ripples (#D4C6A8 -> #BFB08F)
    "coral_sand": ((203, 188, 156), 0.7, 1.8, 0.93, 0.0, 0.45, 0.30),
    # weathered charcoal-brown basalt with damp moss creases (#3F3D39 -> #2C2B29)
    "volcanic_basalt": ((56, 54, 50), 0.55, 3.2, 0.78, -0.18, 0.7, 0.35),
}


def make_seamless(img, band=0.22):
    """Exactly periodic copy of `img` (H, W, C float): blend with its half-period roll so the
    borders come from the (continuous) interior, using a variance-preserving blend
    (a*w + b*(1-w) - mean) / sqrt(w^2 + (1-w)^2) so the blend band keeps full contrast."""
    h, w = img.shape[:2]
    rolled = np.roll(np.roll(img, h // 2, 0), w // 2, 1)

    def edge_w(n):
        x = (np.arange(n) + 0.5) / n
        d = np.minimum(x, 1 - x) / band  # 0 at the border, 1 at `band` inside
        return smoothstep_np(0.0, 1.0, d)

    wgt = np.minimum(edge_w(h)[:, None], edge_w(w)[None, :])[..., None]
    mean = img.reshape(-1, img.shape[2]).mean(0)
    out = mean + ((img - mean) * wgt + (rolled - mean) * (1 - wgt)) / np.sqrt(
        wgt * wgt + (1 - wgt) * (1 - wgt))
    return out


def flatten_low_freq(img, sigma, amount):
    """Remove `amount` of the very-low-frequency brightness variation (macro blotches that
    would visibly repeat when tiled) while keeping hue / fine detail."""
    lum = img.mean(-1)
    low = blur_wrap(lum, sigma)
    gain = (low.mean() / np.maximum(low, 1e-3)) ** amount
    return img * gain[..., None]


def destreak(img, amount=0.85, sigma=6.0):
    """Even out row / column brightness streaks (photo lighting falloff, rut bands) that would
    read as regular stripes once the tile repeats."""
    lum = img.mean(-1)
    g = lum.mean()
    col = ndimage.gaussian_filter1d(lum.mean(0), sigma, mode="wrap")
    row = ndimage.gaussian_filter1d(lum.mean(1), sigma, mode="wrap")
    gain = (g / np.maximum(col, 1e-3))[None, :] ** amount * (g / np.maximum(row, 1e-3))[:, None] ** amount
    return img * gain[..., None]


def grade_to(img, target):
    """Per-channel multiplicative grade so the image mean equals the palette target mean."""
    mean = img.reshape(-1, 3).mean(0)
    return img * (np.array(target, float) / np.maximum(mean, 1e-3))


def cap_saturation(img, max_s):
    """Clamp HSV saturation per texel (keeps value / hue): no neon greens or orange flecks."""
    mx = img.max(-1, keepdims=True)
    mn = img.min(-1, keepdims=True)
    sat = (mx - mn) / np.maximum(mx, 1e-3)
    k = np.where(sat > max_s, max_s / np.maximum(sat, 1e-6), 1.0)
    return mx - (mx - img) * k


def photo_terrain(name):
    target, flat, nstr, rough0, rough_dark, ao_k, max_s = PHOTO_SETS[name]
    src = SRC_DIR / f"{name}_source.jpg"
    img = np.asarray(Image.open(src).convert("RGB").resize((S, S), Image.LANCZOS)).astype(float)
    img = make_seamless(img)
    img = flatten_low_freq(img, S / 10, flat)
    img = destreak(img)
    img = grade_to(img, target)
    img = cap_saturation(img, max_s)
    img = grade_to(img, target)
    albedo = np.clip(img, 0, 255)
    lum = albedo.mean(-1) / 255.0
    # height: mid/high-frequency luminance (dark joints, ruts and crevices are low)
    height = blur_wrap(lum, 1.0) - blur_wrap(lum, 22.0)
    height = height / (np.abs(height).max() + 1e-6)
    ao = np.clip(ao_from_height(height, 6.0, 1.2), 0, 1)
    ao = 1.0 - ao_k * (1.0 - ao)
    dark = 1.0 - norm01(blur_wrap(lum, 2.0))
    rough = np.clip(rough0 + rough_dark * (dark - 0.5), 0.3, 1.0)
    save_set(name, albedo, height * 6.0, nstr, rough, ao)


# Grass cards (512^2 RGBA, 4x supersampled) for the 4 stratified [[world.grass]] bands.
# Tintable neutral-olive values: pack.toml tint_base / tint_tip multiply these, landing in
# PALETTE.md sec. 3. Root at the bottom edge, >= 3 px alpha-0 margin on top / left / right,
# every rib/vein kept inside its blade (leaf_painter), colour bled under transparent texels.
CARD = 512
SUP = 4
G_DEEP = np.array([118, 132, 98])  # shaded base / inner blades
G_MID = np.array([168, 184, 136])  # main blade
G_TIP = np.array([206, 216, 168])  # sunlit tip
G_DRY = np.array([222, 208, 158])  # sun-bleached sedge tips


def _lp():
    import sys
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import leaf_painter
    return leaf_painter


def grass_blade(cv, rng, x0, h, lean, w0, c0, c1, flop=False):
    lp = _lp()
    base = np.array([x0, CARD + 2.0])
    tip = np.array([x0 + lean * h, CARD - h])
    if flop:  # arching blade falling over to one side
        tip = np.array([x0 + np.sign(lean + 1e-3) * h * 0.75, CARD - h * 0.45])
        ctrl = np.array([x0 + lean * h * 0.3, CARD - h * 0.95])
    else:
        ctrl = np.array([x0 + lean * h * 0.25, CARD - h * 0.6])
    pts = lp.bezier([base, ctrl, tip], 22)
    t = np.linspace(0, 1, 22)
    widths = w0 * (1 - t) ** 0.7 + 0.15
    cv.blade(pts, widths, c0, c1, fold_dark=0.84, rib=0.08, rib_frac=0.18)


def card_coastal_sedge():
    """Low coastal tuft (10-22 u): dense short arching sedge, sun-bleached straw tips."""
    lp = _lp()
    rng = np.random.default_rng(502)
    cv = lp.Canvas(CARD, CARD, SUP)
    for i in range(140):
        x0 = CARD * (0.5 + np.clip(rng.normal(0, 0.12), -0.3, 0.3))
        h = CARD * rng.uniform(0.35, 0.9)
        lean = rng.normal(0, 0.28)
        dry = rng.random() < 0.35
        c0 = G_DEEP * rng.uniform(0.85, 1.05)
        c1 = (G_DRY if dry else G_TIP) * rng.uniform(0.9, 1.04)
        grass_blade(cv, rng, x0, h, lean, CARD * rng.uniform(0.010, 0.018), c0, c1,
                    flop=rng.random() < 0.2)
    return cv.finish(TEX_DIR / "grass_coastal_sedge.png", margin=3)


def card_sword_fern():
    """Tropical fern frond clump (26-58 u): arching pinnate sword-fern fronds."""
    lp = _lp()
    rng = np.random.default_rng(501)
    cv = lp.Canvas(CARD, CARD, SUP)
    nf = 9
    order = sorted(range(nf), key=lambda i: abs(i - (nf - 1) / 2), reverse=True)
    for i in order:  # outer (lower, darker) fronds first, upright centre fronds on top
        spread = (i - (nf - 1) / 2) / ((nf - 1) / 2)
        root = np.array([CARD * 0.5 + spread * 6, CARD + 2.0])
        a = abs(spread)
        tip = np.array([CARD * (0.5 + 0.43 * spread), CARD * (0.12 + 0.50 * a ** 1.3)])
        ctrl = np.array([CARD * (0.5 + 0.30 * spread), CARD * (0.12 + 0.12 * a + 0.05 * rng.random())])
        pts = lp.bezier([root, ctrl, tip], 40)
        k = 0.8 + 0.25 * (1 - abs(spread))
        cv.pinnate(pts, CARD * 0.085, CARD * 0.022, G_DEEP * k, G_TIP * k, rachis_w=2.2,
                   start=0.12, count=26, angle=1.05, droop=0.15, fold_dark=0.8, taper=0.55,
                   rng=rng)
    return cv.finish(TEX_DIR / "grass_sword_fern.png", margin=3)


def card_broadleaf():
    """Chest-high broad-leaf jungle plant (54-108 u): heliconia / wild-ginger style broad
    ovate leaves on long petioles + a few lance leaves at the base."""
    lp = _lp()
    rng = np.random.default_rng(503)
    cv = lp.Canvas(CARD, CARD, SUP)
    for i in range(8):  # basal lance leaves
        x0 = CARD * (0.5 + rng.normal(0, 0.08))
        side = -1 if i % 2 else 1
        base = (x0, CARD + 2.0)
        tip = (x0 + side * CARD * rng.uniform(0.12, 0.3), CARD * rng.uniform(0.5, 0.7))
        cv.broad_leaf(base, tip, CARD * 0.06, G_DEEP * 0.9, G_MID * 0.95, shape="lance",
                      bend=side * 0.08, veins=0)
    leaves = [(-0.30, 0.40, 0.20, -1), (0.30, 0.36, 0.21, 1), (-0.06, 0.12, 0.22, -1),
              (0.12, 0.20, 0.20, 1), (-0.18, 0.62, 0.16, -1), (0.2, 0.62, 0.15, 1)]
    for lx, ly, ls, side in leaves:
        junc = np.array([CARD * (0.5 + lx * 0.45), CARD * (ly + 0.22)])
        tip = np.array([CARD * (0.5 + lx * 1.15 + side * 0.06), CARD * (ly + 0.02)])
        # petiole from the root to the leaf junction (drawn first, under the blade)
        pet = lp.bezier([(CARD * 0.5 + lx * 30, CARD + 2.0), (CARD * (0.5 + lx * 0.3), CARD * 0.8), junc], 16)
        cv.blade(pet, np.linspace(CARD * 0.016, CARD * 0.008, 16), G_DEEP, G_MID * 0.9)
        k = rng.uniform(0.92, 1.06)
        cv.broad_leaf(junc, tip, CARD * ls * 0.62, G_MID * k * 0.95, G_TIP * k,
                      shape="ovate", bend=side * 0.06, veins=8, n=30)
    return cv.finish(TEX_DIR / "grass_broadleaf.png", margin=3)


def card_mangrove_reeds():
    """Tall marsh cluster (48-112 u): reeds + young elephant-ear (taro) and palm shoots."""
    lp = _lp()
    rng = np.random.default_rng(504)
    cv = lp.Canvas(CARD, CARD, SUP)
    for i in range(70):  # tall reeds behind
        x0 = CARD * (0.5 + np.clip(rng.normal(0, 0.15), -0.4, 0.4))
        grass_blade(cv, rng, x0, CARD * rng.uniform(0.6, 0.95), rng.normal(0, 0.08),
                    CARD * rng.uniform(0.008, 0.013), G_DEEP * rng.uniform(0.85, 1.0),
                    (G_DRY if rng.random() < 0.2 else G_TIP) * rng.uniform(0.9, 1.0))
    for side in (-1, 1):  # young palm shoots: narrow pinnate fans
        root = np.array([CARD * (0.5 + side * 0.12), CARD + 2.0])
        tip = np.array([CARD * (0.5 + side * 0.36), CARD * 0.16])
        pts = lp.bezier([root, (CARD * (0.5 + side * 0.16), CARD * 0.35), tip], 30)
        cv.pinnate(pts, CARD * 0.07, CARD * 0.016, G_DEEP, G_TIP, rachis_w=2.0, start=0.2,
                   count=18, angle=0.6, droop=0.35, taper=0.4, rng=rng)
    for lx, ly, ls, side in ((-0.14, 0.34, 0.2, -1), (0.1, 0.24, 0.22, 1), (0.0, 0.52, 0.17, 1)):
        junc = np.array([CARD * (0.5 + lx), CARD * (ly + 0.16)])
        tip = np.array([CARD * (0.5 + lx + side * 0.2), CARD * (ly + 0.2)])
        pet = lp.bezier([(CARD * 0.5, CARD + 2.0), (CARD * (0.5 + lx * 0.5), CARD * 0.7), junc], 16)
        cv.blade(pet, np.linspace(CARD * 0.018, CARD * 0.009, 16), G_DEEP, G_MID)
        cv.broad_leaf(junc, tip, CARD * ls * 0.75, G_MID, G_TIP, shape="sagittate", lobe=0.32,
                      bend=-side * 0.05, veins=6)
    return cv.finish(TEX_DIR / "grass_mangrove_reeds.png", margin=3)


# --------------------------------------------------------------------------------------------
# Sunny tropical sky: 6 cubemap faces + drifting trade-wind cloud layer
# --------------------------------------------------------------------------------------------
SKY_DIR = TEX_DIR / "sky_env"
SKY_N = 1024
SKY_ZENITH = "#1E6FD9"
SKY_MID = "#4FA3E8"
SKY_HORIZON = "#A8D8F5"
CLOUD_TOP = "#F5F8FC"
CLOUD_UNDER = "#C7DDF0"


def srgb_to_lin(c):
    c = np.asarray(c, float) / 255.0
    return np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4)


def lin_to_srgb8(c):
    c = np.clip(c, 0, 1)
    s = np.where(c <= 0.0031308, c * 12.92, 1.055 * np.power(c, 1 / 2.4) - 0.055)
    return (s * 255 + 0.5).astype(np.uint8)


def hex_lin(h):
    return srgb_to_lin([int(h[i:i + 2], 16) for i in (1, 3, 5)])


def sun_dir_from_pack():
    """Direction TOWARD the sun (id Tech 3 Z-up) = -[world.sun].direction from pack.toml."""
    import tomllib
    pk = tomllib.loads((MAP_DIR / "pack.toml").read_text())
    d = -np.array(pk["world"]["sun"]["direction"], float)
    return d / np.linalg.norm(d)


def face_dirs(face, n):
    """Unit view directions for every texel of one farbox face, matching the ETGold client
    (q3_sky.wgsl sky_farbox_uv / visual_lab sky_probe sample_et_farbox, incl. sky_texorder):
    u = (s + 1) / 2, v = 1 - (t + 1) / 2 per face."""
    v, u = (np.mgrid[0:n, 0:n] + 0.5) / n
    s = 2 * u - 1
    t = 1 - 2 * v
    one = np.ones_like(s)
    d = {"rt": (one, -s, t), "lf": (-one, s, t), "bk": (s, one, t), "ft": (-s, -one, t),
         "up": (-t, -s, one), "dn": (t, -s, -one)}[face]
    d = np.stack(d, -1)
    return d / np.linalg.norm(d, axis=-1, keepdims=True)


def _periodic_sample(tex, x, y):
    """Bilinear wrap sample of a periodic 2D field at float texel coords."""
    n = tex.shape[0]
    return ndimage.map_coordinates(tex, [np.mod(y, n), np.mod(x, n)], order=1, mode="grid-wrap")


def cloud_field(n, seed, cells=7):
    """Seamless puffy cumulus density in [0, 1]: a low-frequency 'where clouds are' mask times
    rounded billows (periodic Worley puffs + FFT noise), softly blurred (all periodic)."""
    mask = norm01(spectral(n, seed, beta=3.2, fmin=2, fmax=10))
    f1, _, _ = worley(n, cells * 3, seed + 3, jitter=0.9)
    puffs = np.clip(1.0 - f1 / 0.75, 0, 1) ** 0.8  # rounded cauliflower lobes
    f1b, _, _ = worley(n, cells * 7, seed + 4, jitter=0.9)
    small = np.clip(1.0 - f1b / 0.8, 0, 1) ** 0.9
    billow = norm01(spectral(n, seed + 1, beta=2.4, fmin=3, fmax=n / 12))
    d = 0.55 * mask + 0.2 * puffs * mask + 0.1 * small * mask + 0.25 * billow * mask
    return norm01(blur_wrap(d, 1.5))


def sky_color(d, sun):
    """Linear RGB of the clear sky (gradient + warm sun glow + soft disc) for directions d."""
    zen, mid, hor = hex_lin(SKY_ZENITH), hex_lin(SKY_MID), hex_lin(SKY_HORIZON)
    elev = np.degrees(np.arcsin(np.clip(d[..., 2], -1, 1)))
    stops = [(-90, hor * 0.93), (0, hor), (4, hor * 0.82 + mid * 0.18), (14, mid * 0.75 + hor * 0.25),
             (30, mid), (55, mid * 0.45 + zen * 0.55), (90, zen)]
    col = np.zeros(d.shape)
    xs = [s[0] for s in stops]
    for c in range(3):
        col[..., c] = np.interp(elev, xs, [s[1][c] for s in stops])
    cosang = np.clip((d * sun).sum(-1), -1, 1)
    warm = np.array([1.0, 0.93, 0.80])
    # broad aureole brightening the horizon on the sun side + tight warm glow + disc
    aureole = 0.22 * np.exp((cosang - 1) * 3.0) * (0.6 + 0.4 * np.exp(-np.maximum(elev, 0) / 25))
    glow = 0.55 * np.exp((cosang - 1) * 40.0)
    disc = np.clip((cosang - math.cos(math.radians(1.1))) / (math.cos(math.radians(0.6))
                                                         - math.cos(math.radians(1.1))), 0, 1)
    col = col + warm * (aureole + glow)[..., None]
    col = col * (1 - disc[..., None]) + np.array([1.0, 0.99, 0.95]) * 3.0 * disc[..., None]
    return col


def sky_faces():
    SKY_DIR.mkdir(parents=True, exist_ok=True)
    sun = sun_dir_from_pack()
    print(f"  sun toward {sun.round(3)} (elev {math.degrees(math.asin(sun[2])):.1f} deg, "
          f"az {math.degrees(math.atan2(sun[1], sun[0])):.1f} deg)")
    field = cloud_field(1024, 911, cells=6)
    top_c, und_c = hex_lin(CLOUD_TOP), hex_lin(CLOUD_UNDER)
    hor = hex_lin(SKY_HORIZON)
    sun_xy = sun[:2] / (np.linalg.norm(sun[:2]) + 1e-9)
    for face in ("rt", "bk", "lf", "ft", "up", "dn"):
        d = face_dirs(face, SKY_N)
        col = sky_color(d, sun)
        # low trade-wind cumulus band baked on the far horizon (overhead clouds come from the
        # scrolling clouds.png stage): project onto a cloud deck, thin out toward the zenith
        e = d[..., 2]
        above = e > 0.0
        k = 1.0 / np.maximum(e + 0.045, 1e-3)
        px = d[..., 0] * k * 75.0
        py = d[..., 1] * k * 75.0
        dens = _periodic_sample(field, px, py)
        dens_s = _periodic_sample(field, px + sun_xy[0] * 6, py + sun_xy[1] * 6)
        band = np.clip(1.0 - (e - 0.02) / 0.40, 0, 1) * np.clip(e / 0.010, 0, 1)
        cov = np.clip((dens - 0.50) / 0.14, 0, 1) ** 1.2 * band * above
        lit = np.clip(0.6 + (dens - dens_s) * 5.0 - 0.25 * np.clip((dens - 0.6) / 0.3, 0, 1), 0, 1)
        ccol = und_c + (top_c - und_c) * lit[..., None]
        haze = np.clip(np.exp(-np.maximum(e, 0) / 0.05), 0, 1)[..., None]  # distant -> haze
        ccol = ccol * (1 - 0.55 * haze) + hor * 0.55 * haze
        col = col * (1 - cov[..., None] * 0.92) + ccol * (cov[..., None] * 0.92)
        Image.fromarray(lin_to_srgb8(col), "RGB").save(SKY_DIR / f"sky_{face}.png", optimize=True)
        print(f"  sky_env/sky_{face}.png")


def sky_clouds():
    """clouds.png: 1024^2 seamless RGBA sunlit cumulus with clean alpha (alpha = 0 clear sky,
    RGB bled everywhere so the blend never fringes)."""
    n = 1024
    dens = cloud_field(n, 4243, cells=5)
    cov = np.clip((dens - 0.46) / 0.16, 0, 1) ** 1.1
    shift = np.roll(np.roll(dens, 7, 0), -6, 1)
    lit = np.clip(0.65 + (dens - shift) * 5.0 - 0.3 * np.clip((dens - 0.62) / 0.3, 0, 1), 0, 1)
    top_c, und_c = hex_lin(CLOUD_TOP), hex_lin(CLOUD_UNDER)
    rgb = und_c + (top_c - und_c) * lit[..., None]
    alpha = np.where(cov < 0.02, 0.0, np.clip(cov * 0.95, 0, 0.95))
    out = np.concatenate([lin_to_srgb8(rgb), (alpha * 255 + 0.5).astype(np.uint8)[..., None]], -1)
    Image.fromarray(out, "RGBA").save(SKY_DIR / "clouds.png", optimize=True)
    print(f"  sky_env/clouds.png coverage {float((alpha > 0.3).mean()):.2f}")


# --------------------------------------------------------------------------------------------
# QA contact sheets (gitignored preview_*.png under reference/qa/)
# --------------------------------------------------------------------------------------------
QA_DIR = MAP_DIR / "reference" / "qa"


def qa_sheets():
    QA_DIR.mkdir(parents=True, exist_ok=True)
    names = ["coral_sand", "tropical_jungle", "volcanic_basalt", "laterite_mud"]
    T = 256
    sheet = Image.new("RGB", (T * 3 * 2 + 16, T * 3 * 2 + 16), (0, 0, 0))
    for i, n in enumerate(names):
        im = Image.open(TEX_DIR / f"{n}_albedo.png").convert("RGB").resize((T, T), Image.LANCZOS)
        ox, oy = (i % 2) * (T * 3 + 16), (i // 2) * (T * 3 + 16)
        for y in range(3):
            for x in range(3):
                sheet.paste(im, (ox + x * T, oy + y * T))
    sheet.save(QA_DIR / "preview_terrain_3x3.png")
    # full-res 2x2 tile seam check of every set (albedo | normal)
    for n in names:
        a = Image.open(TEX_DIR / f"{n}_albedo.png").convert("RGB")
        nm = Image.open(TEX_DIR / f"{n}_normal.png").convert("RGB")
        s2 = Image.new("RGB", (1024, 512))
        for k, im in enumerate((a, nm)):
            t = im.resize((256, 256), Image.LANCZOS)
            for y in range(2):
                for x in range(2):
                    s2.paste(t, (k * 512 + x * 256, y * 256))
        s2.save(QA_DIR / f"preview_terrain_{n}.png")
    # sky cross (horizontal: lf ft rt bk around, up / dn above / below ft... id-style strip)
    F = 256
    faces = {f: Image.open(SKY_DIR / f"sky_{f}.png").convert("RGB").resize((F, F), Image.LANCZOS)
             for f in ("rt", "bk", "lf", "ft", "up", "dn")}
    cross = Image.new("RGB", (F * 4, F * 3), (0, 0, 0))
    # walking +X(rt) -> -Y(ft) -> -X(lf) -> +Y(bk) keeps right edge -> next left edge seams
    for k, f in enumerate(("rt", "ft", "lf", "bk")):
        cross.paste(faces[f], (k * F, F))
    cross.save(QA_DIR / "preview_sky_strip.png")
    up = Image.new("RGB", (F * 3, F), (0, 0, 0))
    for k, f in enumerate(("ft", "up", "clouds")):
        if f == "clouds":
            c = Image.open(SKY_DIR / "clouds.png").convert("RGBA").resize((F, F), Image.LANCZOS)
            bg = Image.new("RGBA", (F, F), (79, 163, 232, 255))
            bg.alpha_composite(c)
            up.paste(bg.convert("RGB"), (k * F, 0))
        else:
            up.paste(faces[f], (k * F, 0))
    up.save(QA_DIR / "preview_sky_faces.png")
    # grass cards over a neutral + a tinted (pack.toml tint) backdrop
    cards = ["grass_coastal_sedge", "grass_sword_fern", "grass_broadleaf", "grass_mangrove_reeds"]
    gs = Image.new("RGB", (256 * 4, 512), (0, 0, 0))
    tints = [(0.50, 0.56, 0.30), (0.36, 0.51, 0.22), (0.30, 0.45, 0.19), (0.34, 0.47, 0.22)]
    for i, n in enumerate(cards):
        im = Image.open(TEX_DIR / f"{n}.png").convert("RGBA").resize((256, 256), Image.LANCZOS)
        bg = Image.new("RGBA", (256, 256), (128, 134, 140, 255))
        bg.alpha_composite(im)
        gs.paste(bg.convert("RGB"), (i * 256, 0))
        arr = np.asarray(im).astype(float)
        arr[..., :3] *= np.array(tints[i]) * 1.6
        tim = Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8), "RGBA")
        bg2 = Image.new("RGBA", (256, 256), (96, 80, 60, 255))
        bg2.alpha_composite(tim)
        gs.paste(bg2.convert("RGB"), (i * 256, 256))
    gs.save(QA_DIR / "preview_grass_cards.png")
    print(f"  QA sheets -> {QA_DIR}")


# --------------------------------------------------------------------------------------------
# Lagoon water
# --------------------------------------------------------------------------------------------
def lagoon_water():
    dxw = spectral(S, 61, 2.6, 2, 12) * 40
    dyw = spectral(S, 62, 2.6, 2, 12) * 40
    f1, f2, _ = worley(S, 12, 63)
    caus = (1.0 - smoothstep_np(0.0, 0.07, warp(f2 - f1, dxw, dyw))) * \
        np.clip(0.6 + spectral(S, 67, 2.2, 2, 10), 0, 1)
    f1b, f2b, _ = worley(S, 26, 64)
    caus2 = 1.0 - smoothstep_np(0.0, 0.1, warp(f2b - f1b, dxw * 0.6, -dyw * 0.6))
    swell = spectral(S, 65, 2.8, 2, 10)
    chop = spectral(S, 66, 1.4, 16, 200)
    t = norm01(0.6 * swell + 0.25 * chop)
    col = ramp(t, [(0.0, (22, 92, 112)), (0.45, (36, 128, 140)), (0.75, (52, 156, 160)),
                   (1.0, (84, 184, 180))])
    hl = np.clip(0.3 * caus + 0.2 * caus2, 0, 1)[..., None]
    col = col * (1 - 0.5 * hl) + np.array([200, 240, 232]) * 0.5 * hl
    alpha = np.clip(0.62 + 0.08 * swell + 0.18 * hl[..., 0], 0.5, 0.9)
    rgba = np.concatenate([col, (alpha * 255)[..., None]], -1)
    Image.fromarray(np.clip(rgba, 0, 255).astype(np.uint8), "RGBA").save(
        TEX_DIR / "lagoon_water.png", optimize=True)
    print("  lagoon_water.png")


WATER_SHADER = """// Dublon Island custom Q3 shaders (100% original procedural textures,
// generated by maps/dublonisland/scripts/generate_textures.py).

textures/dublonisland/lagoon_water
{
	qer_editorimage textures/dublonisland/lagoon_water.png
	qer_trans 0.6
	surfaceparm water
	surfaceparm trans
	surfaceparm nonsolid
	surfaceparm nomarks
	cull none
	{
		map textures/dublonisland/lagoon_water.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod turb 0 0.02 0 0.08
		tcMod scroll 0.018 0.011
	}
	{
		map textures/dublonisland/lagoon_water.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		alphaGen const 0.35
		tcMod scale 0.5 0.5
		tcMod scroll -0.009 0.014
	}
}
"""


def main():
    import sys
    want = set(sys.argv[1:]) or {"terrain", "grass", "sky", "water", "qa"}
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    SHADER_DIR.mkdir(parents=True, exist_ok=True)
    if "terrain" in want:
        print("terrain materials (photographic sources -> seamless PBR)")
        for name in PHOTO_SETS:
            if (SRC_DIR / f"{name}_source.jpg").is_file():
                photo_terrain(name)
            else:  # procedural fallbacks (laterite_mud has none: its source is required)
                {"coral_sand": coral_sand, "tropical_jungle": tropical_jungle,
                 "volcanic_basalt": volcanic_basalt}[name]()
    if "grass" in want:
        print("grass cards")
        for fn in (card_coastal_sedge, card_sword_fern, card_broadleaf, card_mangrove_reeds):
            info = fn()
            if not info["ok"]:
                raise SystemExit(f"grass card failed margin/fringe check: {info}")
    if "sky" in want:
        print("sky")
        sky_faces()
        sky_clouds()
    if "water" in want:
        print("water")
        lagoon_water()
        (SHADER_DIR / "dublonisland_water.shader").write_text(WATER_SHADER)
        print("  dublonisland_water.shader")
    if "qa" in want:
        qa_sheets()


if __name__ == "__main__":
    main()
