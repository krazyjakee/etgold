#!/usr/bin/env python3
"""Dublon Island original terrain materials, GPU grass cards and lagoon water.

100% procedural / original — no stock or third-party pixels. Outputs under
src/textures/dublon/:

  {coral_sand,tropical_jungle,volcanic_basalt,laterite_mud}_{albedo,normal,orm}.png  (1024^2)
      seamless (all noise is periodic), ORM = R ambient occlusion, G roughness, B metallic (0),
      normals in glTF/OpenGL convention (+X right, +Y up the image, +Z out).
  grass_{sword_fern,coastal_sedge,broadleaf,mangrove_reeds}.png  (512^2 RGBA alpha cards;
      root at the bottom edge, colours bled under transparent texels so mips don't fringe;
      light, fairly neutral greens because [[world.grass]] tint_base/tint_tip multiply them)
  lagoon_water.png (1024^2 RGBA, seamless) + src/scripts/dublon_water.shader

Usage:  python3 -I scripts/generate_textures.py
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter
from scipy import ndimage

MAP_DIR = Path(__file__).resolve().parent.parent
TEX_DIR = MAP_DIR / "src" / "textures" / "dublon"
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


def laterite_mud():
    macro = spectral(S, 41, beta=2.5, fmin=2, fmax=22)
    mid = spectral(S, 42, beta=1.6, fmin=10, fmax=160)
    fine = spectral(S, 43, beta=0.8, fmin=60)
    tone = norm01(0.5 * macro + 0.35 * mid + 0.15 * fine)
    albedo = ramp(tone, [(0.0, (92, 46, 26)), (0.35, (124, 64, 34)), (0.65, (148, 82, 44)),
                         (1.0, (172, 108, 62))])
    # damp darker patches / shallow puddles
    damp = np.clip(spectral(S, 44, 2.6, 2, 14) * 1.5 - 0.2, 0, 1)
    puddle = smoothstep_np(0.55, 0.75, damp)
    albedo *= (1 - 0.35 * damp)[..., None]
    albedo = albedo * (1 - 0.35 * puddle[..., None]) + np.array([70, 54, 40]) * 0.35 * puddle[..., None]
    # gravel: mixed basalt / coral / ironstone pebbles
    f1, f2, cid = worley(S, 70, 45, jitter=0.95)
    rsz = 0.25 + 0.3 * h01(cid, 7)
    peb = smooth_cell(f1, rsz) * (h01(cid, 8) < 0.6) * (1 - puddle)
    kind = h01(cid, 9) * 7
    pcol = np.select([kind[..., None] < 3, kind[..., None] < 5],
                     [np.array([70, 64, 60]), np.array([186, 170, 140])],
                     np.array([112, 54, 30]))
    pshade = (0.75 + 0.5 * h01(cid, 10))[..., None]
    pk = np.clip(peb * 2.5, 0, 1)[..., None]
    albedo = albedo * (1 - pk) + pcol * pshade * pk
    f1b, _, cidb = worley(S, 28, 46)
    stones = smooth_cell(f1b, 0.18) * (h01(cidb, 11) < 0.12)
    sk = np.clip(stones * 2.5, 0, 1)[..., None]
    albedo = albedo * (1 - sk) + np.array([84, 74, 66]) * sk
    height = 0.3 * macro + 0.25 * mid + 0.08 * fine + 0.55 * peb + 0.8 * stones - 0.3 * puddle
    ao = ao_from_height(height, 3.0, 1.4)
    albedo *= (0.75 + 0.25 * ao)[..., None]
    rough = 0.86 - 0.5 * puddle - 0.15 * damp + 0.05 * fine
    save_set("laterite_mud", albedo, height * 10.0, 1.0, rough, 0.5 + 0.5 * ao)


# --------------------------------------------------------------------------------------------
# Grass cards (512^2 RGBA, drawn 4x supersampled)
# --------------------------------------------------------------------------------------------
CARD = 512
SUP = 4
CS = CARD * SUP


def bezier(p0, p1, p2, n):
    t = np.linspace(0, 1, n)[:, None]
    return (1 - t) ** 2 * np.array(p0) + 2 * (1 - t) * t * np.array(p1) + t ** 2 * np.array(p2)


def finish_card(img, name):
    """Downsample with premultiplied alpha, bleed colours into transparent texels, save."""
    a = np.asarray(img).astype(float) / 255.0
    pm = a[..., :3] * a[..., 3:4]
    small = Image.fromarray((np.concatenate([pm, a[..., 3:4]], -1) * 255).astype(np.uint8),
                            "RGBA").resize((CARD, CARD), Image.BOX)
    s = np.asarray(small).astype(float) / 255.0
    alpha = s[..., 3]
    rgb = np.where(alpha[..., None] > 1e-3, s[..., :3] / np.maximum(alpha[..., None], 1e-3), 0)
    # colour bleed: nearest opaque texel colour for every transparent texel
    solid = alpha > 0.5
    if solid.any():
        _, (iy, ix) = ndimage.distance_transform_edt(~solid, return_indices=True)
        bleed = rgb[iy, ix]
        rgb = np.where(solid[..., None], rgb, bleed)
    # clean alpha: crush near-zero dust, keep AA edges
    alpha = np.where(alpha < 0.06, 0.0, alpha)
    out = np.concatenate([np.clip(rgb, 0, 1), alpha[..., None]], -1)
    Image.fromarray((out * 255 + 0.5).astype(np.uint8), "RGBA").save(TEX_DIR / name, optimize=True)
    print(f"  {name}: coverage {float((alpha > 0.5).mean()):.2f}")


def shade(c, k):
    return tuple(int(max(0, min(255, v * k))) for v in c) + (255,)


def card_sword_fern():
    rng = np.random.default_rng(501)
    img = Image.new("RGBA", (CS, CS), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    root = (CS * 0.5, CS * 0.995)
    nf = 9
    for i in range(nf):
        side = -1 if i % 2 else 1
        spread = (i - (nf - 1) / 2) / ((nf - 1) / 2)
        tip = (CS * (0.5 + 0.46 * spread + rng.uniform(-0.03, 0.03)),
               CS * (0.06 + 0.22 * abs(spread) ** 1.6 + rng.uniform(0, 0.05)))
        ctrl = (CS * (0.5 + 0.18 * spread), CS * (0.25 + 0.1 * rng.random()))
        pts = bezier(root, ctrl, tip, 60)
        base_col = np.array([150, 186, 112]) * rng.uniform(0.85, 1.08)
        lw = int(CS * 0.007)
        d.line([tuple(p) for p in pts], fill=shade(base_col, 0.62), width=lw)
        n = 46
        for k in range(4, n):
            t = k / n
            j = int(t * 59)
            p = pts[j]
            tang = pts[min(j + 1, 59)] - pts[max(j - 1, 0)]
            tang /= np.linalg.norm(tang) + 1e-9
            nrm = np.array([-tang[1], tang[0]])
            length = CS * 0.085 * math.sin(math.pi * min(1.0, t * 1.15)) ** 0.7 * (1.08 - 0.5 * t)
            width = length * 0.2
            for s_ in (-1, 1):
                dirv = (nrm * s_ * 0.8 + tang * 0.55)
                dirv /= np.linalg.norm(dirv)
                tipp = p + dirv * length
                side_v = np.array([-dirv[1], dirv[0]]) * width * 0.5
                poly = [tuple(p + side_v), tuple(p + dirv * length * 0.45 + side_v * 1.1),
                        tuple(tipp), tuple(p + dirv * length * 0.45 - side_v * 1.1),
                        tuple(p - side_v)]
                c = base_col * (0.9 + 0.25 * t) * rng.uniform(0.92, 1.08)
                d.polygon(poly, fill=shade(c, 1.0))
                d.line([tuple(p), tuple(tipp)], fill=shade(c, 0.8), width=max(1, lw // 3))
    finish_card(img, "grass_sword_fern.png")


def card_coastal_sedge():
    rng = np.random.default_rng(502)
    img = Image.new("RGBA", (CS, CS), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    for i in range(110):
        x0 = CS * (0.5 + rng.normal(0, 0.11))
        root = (x0, CS * 0.998)
        lean = rng.normal(0, 0.22)
        h = CS * rng.uniform(0.45, 0.95)
        tip = (x0 + lean * CS * 0.55, CS - h)
        if rng.random() < 0.25:  # a few blades flop over
            tip = (x0 + np.sign(lean + 1e-3) * CS * rng.uniform(0.3, 0.45), CS * rng.uniform(0.35, 0.6))
        ctrl = (x0 + lean * CS * 0.12, CS - h * 0.6)
        pts = bezier(root, ctrl, tip, 40)
        w0 = CS * rng.uniform(0.006, 0.012)
        left, right = [], []
        for k, p in enumerate(pts):
            t = k / 39
            tang = pts[min(k + 1, 39)] - pts[max(k - 1, 0)]
            tang /= np.linalg.norm(tang) + 1e-9
            nrm = np.array([-tang[1], tang[0]]) * w0 * (1 - t) ** 0.8
            left.append(tuple(p + nrm))
            right.append(tuple(p - nrm))
        c0 = np.array([188, 206, 140]) * rng.uniform(0.82, 1.06)
        d.polygon(left + right[::-1], fill=shade(c0, 1.0))
        # straw tip
        tip_pts = left[30:] + right[30:][::-1]
        d.polygon(tip_pts, fill=shade(np.array([226, 214, 160]) * rng.uniform(0.9, 1.05), 1.0))
    for i in range(7):  # seed heads
        x = CS * (0.5 + rng.normal(0, 0.12))
        top = CS * rng.uniform(0.08, 0.3)
        d.line([(x, CS), (x + rng.normal(0, CS * 0.02), top)], fill=(176, 170, 120, 255),
               width=int(CS * 0.004))
        d.ellipse([x - CS * 0.008, top - CS * 0.03, x + CS * 0.008, top + CS * 0.03],
                  fill=(196, 176, 120, 255))
    finish_card(img, "grass_coastal_sedge.png")


def heart_leaf(cx, cy, size, angle, droop):
    pts = []
    for k in range(60):
        t = k / 59 * 2 * math.pi
        # sagittate (arrow-head) taro leaf outline
        x = 16 * math.sin(t) ** 3
        y = 13 * math.cos(t) - 5 * math.cos(2 * t) - 2 * math.cos(3 * t) - math.cos(4 * t)
        x, y = x / 17.0, -y / 17.0
        y += droop * x * x
        pts.append((x, y))
    ca, sa = math.cos(angle), math.sin(angle)
    return [(cx + size * (x * ca - y * sa), cy + size * (x * sa + y * ca)) for x, y in pts]


def card_broadleaf():
    rng = np.random.default_rng(503)
    img = Image.new("RGBA", (CS, CS), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    leaves = [(-0.26, 0.42, 0.20), (0.27, 0.40, 0.21), (0.0, 0.22, 0.24), (-0.12, 0.58, 0.16),
              (0.15, 0.62, 0.15)]
    for lx, ly, ls in leaves:
        cx, cy = CS * (0.5 + lx), CS * ly
        size = CS * ls
        ang = math.pi + lx * 1.4 + rng.normal(0, 0.1)  # tips point down & outward
        stem_top = (cx, cy - size * 0.55)
        d.line([(CS * 0.5 + lx * CS * 0.1, CS), (cx, cy + size * 0.2), stem_top],
               fill=(124, 150, 82, 255), width=int(CS * 0.012))
        c = np.array([150, 196, 104]) * rng.uniform(0.85, 1.05)
        poly = heart_leaf(cx, cy, size, ang, droop=0.25)
        d.polygon(poly, fill=shade(c, 1.0))
        # lighter half for a fold highlight
        d.polygon([poly[i] for i in range(0, 31)] + [(cx, cy)], fill=shade(c, 1.12))
        # veins: midrib from the petiole junction to the leaf tip, paired laterals
        vc = shade(c, 1.25)
        tipp = np.array(poly[30])
        notch = np.array(poly[0])
        junc = notch + (tipp - notch) * 0.22
        veins = Image.new("RGBA", (CS, CS), (0, 0, 0, 0))
        dv = ImageDraw.Draw(veins)
        dv.line([tuple(junc), tuple(tipp)], fill=vc, width=int(CS * 0.006))
        axis = tipp - junc
        perp = np.array([-axis[1], axis[0]])
        for k in range(1, 7):
            t = k / 7.0
            base_pt = junc + axis * t * 0.85
            for sgn in (-1, 1):
                end = base_pt + perp * sgn * 0.6 * (1.0 - 0.5 * t) + axis * 0.18
                dv.line([tuple(base_pt), tuple(end)], fill=vc, width=max(2, int(CS * 0.003)))
        leaf_mask = Image.new("L", (CS, CS), 0)
        ImageDraw.Draw(leaf_mask).polygon(poly, fill=255)
        leaf_mask = leaf_mask.filter(ImageFilter.MinFilter(9))  # keep veins inside the rim
        va = np.minimum(np.asarray(veins)[..., 3], np.asarray(leaf_mask))
        veins.putalpha(Image.fromarray(va.astype(np.uint8)))
        img.alpha_composite(veins)
    # wild ginger lance leaves around the base
    for i in range(10):
        x0 = CS * (0.5 + rng.normal(0, 0.14))
        tip = (x0 + rng.normal(0, CS * 0.18), CS * rng.uniform(0.45, 0.7))
        pts = bezier((x0, CS), (x0, CS * 0.8), tip, 30)
        left, right = [], []
        for k, p in enumerate(pts):
            t = k / 29
            tang = pts[min(k + 1, 29)] - pts[max(k - 1, 0)]
            tang /= np.linalg.norm(tang) + 1e-9
            w = CS * 0.03 * math.sin(math.pi * t) ** 0.8 + CS * 0.002
            nrm = np.array([-tang[1], tang[0]]) * w
            left.append(tuple(p + nrm))
            right.append(tuple(p - nrm))
        d.polygon(left + right[::-1], fill=shade(np.array([140, 178, 96]) * rng.uniform(0.8, 1.0), 1))
    finish_card(img, "grass_broadleaf.png")


def card_mangrove_reeds():
    rng = np.random.default_rng(504)
    img = Image.new("RGBA", (CS, CS), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    for i in range(80):
        x0 = CS * (0.5 + rng.normal(0, 0.15))
        h = CS * rng.uniform(0.6, 0.99)
        lean = rng.normal(0, 0.07)
        tip = (x0 + lean * CS, CS - h)
        pts = bezier((x0, CS), (x0 + lean * CS * 0.2, CS - h * 0.5), tip, 40)
        w0 = CS * rng.uniform(0.005, 0.01)
        left, right = [], []
        for k, p in enumerate(pts):
            t = k / 39
            tang = pts[min(k + 1, 39)] - pts[max(k - 1, 0)]
            tang /= np.linalg.norm(tang) + 1e-9
            nrm = np.array([-tang[1], tang[0]]) * w0 * (1 - 0.85 * t)
            left.append(tuple(p + nrm))
            right.append(tuple(p - nrm))
        c = np.array([150, 184, 112]) * rng.uniform(0.72, 1.0)
        d.polygon(left + right[::-1], fill=shade(c, 1.0))
        if rng.random() < 0.16:  # brown seed plume
            px, py = tip
            for k in range(14):
                a = -math.pi / 2 + rng.normal(0, 0.35)
                L = CS * rng.uniform(0.02, 0.05)
                d.line([(px, py + CS * 0.03), (px + L * math.cos(a), py + CS * 0.03 + L * math.sin(a))],
                       fill=(170, 136, 92, 255), width=int(CS * 0.004))
    # a few broad sedge leaves arching outward at the base
    for i in range(12):
        x0 = CS * (0.5 + rng.normal(0, 0.1))
        side = 1 if i % 2 else -1
        tip = (x0 + side * CS * rng.uniform(0.2, 0.4), CS * rng.uniform(0.35, 0.6))
        pts = bezier((x0, CS), (x0 + side * CS * 0.05, CS * 0.45), tip, 40)
        w0 = CS * 0.014
        left, right = [], []
        for k, p in enumerate(pts):
            t = k / 39
            tang = pts[min(k + 1, 39)] - pts[max(k - 1, 0)]
            tang /= np.linalg.norm(tang) + 1e-9
            nrm = np.array([-tang[1], tang[0]]) * w0 * (1 - t) ** 0.7
            left.append(tuple(p + nrm))
            right.append(tuple(p - nrm))
        d.polygon(left + right[::-1], fill=shade(np.array([132, 168, 100]) * rng.uniform(0.85, 1.0), 1))
    finish_card(img, "grass_mangrove_reeds.png")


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
// generated by maps/dublon_island/scripts/generate_textures.py).

textures/dublon/lagoon_water
{
	qer_editorimage textures/dublon/lagoon_water.png
	qer_trans 0.6
	surfaceparm water
	surfaceparm trans
	surfaceparm nonsolid
	surfaceparm nomarks
	cull none
	{
		map textures/dublon/lagoon_water.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod turb 0 0.02 0 0.08
		tcMod scroll 0.018 0.011
	}
	{
		map textures/dublon/lagoon_water.png
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		alphaGen const 0.35
		tcMod scale 0.5 0.5
		tcMod scroll -0.009 0.014
	}
}
"""


def main():
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    SHADER_DIR.mkdir(parents=True, exist_ok=True)
    print("terrain materials")
    coral_sand()
    tropical_jungle()
    volcanic_basalt()
    laterite_mud()
    print("grass cards")
    card_sword_fern()
    card_coastal_sedge()
    card_broadleaf()
    card_mangrove_reeds()
    print("water")
    lagoon_water()
    (SHADER_DIR / "dublon_water.shader").write_text(WATER_SHADER)
    print("  dublon_water.shader")


if __name__ == "__main__":
    main()
