#!/usr/bin/env python3
"""Original (100% procedural) Micronesian foliage textures for the Dublon Island foliage kit.

Every colour comes from maps/dublonisland/PALETTE.md sec. 3 (one cohesive olive-emerald band
for ALL species: #1F3316 deep shade -> #385723 / #496B2B mid leaf -> #5C7D34 / #6E8F3E sunlit
tip; dead fronds #87774B - #9E8D5C; bark #5B4E3F - #756857; hibiscus blossoms #D93B3B /
#E8A838 kept under 5% of the card).

Alpha cards (RGBA PNG) are painted with maps/dublonisland/scripts/leaf_painter.py: every
blade / lobe / leaflet is a closed polygon and every rib or vein is computed inside it (no
stray strokes can stick out of a leaf), alpha is cleanly downsampled (exact premultiplied box
filter), every non-root edge keeps a >= 3 px alpha = 0 margin, and the nearest leaf colour is
bled under every transparent texel (no black / white mip fringe). The GLBs sample them with
CLAMP_TO_EDGE (blender_prop_lib sets EXTEND on MASK textures).

  palm_frond.png (256x1024)       pinnate coconut frond, rachis on the centre line, base at v=0
  palm_frond_dead.png (256x1024)  dried brown hanging frond, collapsed leaflets
  broadleaf_cluster.png (512^2)   deeply lobed breadfruit leaves radiating from the bottom centre
  jungle_cluster.png (512^2)      dense small-leaf banyan / fig foliage clump on twigs
  mangrove_cluster.png (512^2)    leathery elliptic mangrove leaf rosettes
  banana_leaf.png (256x1024)      single paddle banana leaf with midrib, parallel veins, tears
  banana_leaf_dead.png (256x1024) dry brown shredded hanging banana leaf
  pandanus_rosette.png (512^2)    long drooping strap leaves fanning from the bottom centre
  bamboo_leaves.png (512^2)       lanceolate bamboo leaf sprays on twigs
  hibiscus_bush.png (512^2)       dense ovate hibiscus leaves with a few red / gold flowers
  fern_cap.png (512^2)            fern fronds for mossy rock caps
Opaque tileable (albedo JPG + normal PNG), graded to the palette:
  palm_bark, tree_bark, bamboo_culm, banana_stem, moss
  basalt_rock (albedo/n/orm copied from the terrain volcanic_basalt set -> exact ground match)

Usage:  python3 -I maps/dublonisland/props/foliage/textures/make_foliage_textures.py
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

import numpy as np
from PIL import Image
from scipy import ndimage

OUT = Path(__file__).resolve().parent
sys.path.insert(0, str(OUT.parents[2] / "scripts"))
import leaf_painter as lp  # noqa: E402

DEEP = lp.hexc("#1F3316")
DEEP2 = lp.hexc("#2B421D")
MID = lp.hexc("#385723")
MID2 = lp.hexc("#496B2B")
SUN = lp.hexc("#5C7D34")
TIP = lp.hexc("#6E8F3E")
DEAD = lp.hexc("#87774B")
DEAD2 = lp.hexc("#9E8D5C")
DEAD_DARK = lp.hexc("#6B5C3A")
FLOWER_RED = lp.hexc("#D93B3B")
FLOWER_GOLD = lp.hexc("#E8A838")
CARDS: dict[str, dict] = {}


# --------------------------------------------------------------------------------------------
def spectral(shape, seed, beta=2.0, fmin=1.0, fmax=None):
    h, w = shape
    rng = np.random.default_rng(seed)
    fy = np.fft.fftfreq(h)[:, None] * h
    fx = np.fft.rfftfreq(w)[None, :] * w
    f = np.hypot(fx, fy)
    amp = np.where(f >= fmin, 1 / np.maximum(f, 1e-6) ** (beta / 2), 0)
    if fmax:
        amp *= np.exp(-(f / fmax) ** 2)
    out = np.fft.irfft2(amp * (rng.standard_normal(f.shape) + 1j * rng.standard_normal(f.shape)),
                        s=shape)
    out -= out.mean()
    return out / (np.abs(out).max() + 1e-9)


# --------------------------------------------------------------------------------------------
# Alpha cards
# --------------------------------------------------------------------------------------------
def save_card(cv, name, root_edge):
    info = cv.finish(OUT / name, margin=3, root_edge=root_edge)
    CARDS[name] = info
    return info


def palm_frond(name, dead=False, seed=1):
    """Pinnate coconut frond: rachis up the centre (base at the bottom edge = v 0), ~40 long
    narrow leaflets per side angled toward the tip, tapering at both ends."""
    rng = np.random.default_rng(seed)
    W, H = 256, 1024
    cv = lp.Canvas(W, H, 4)
    pts = lp.bezier([(W / 2, H + 2), (W / 2 + 4, H * 0.5), (W / 2, 18)], 80)
    if dead:
        cv.pinnate(pts, 116, 11.0, DEAD_DARK, DEAD2, rachis_w=6.5, start=0.05, count=50,
                   angle=0.42, droop=0.0, fold_dark=0.82, taper=0.4, rng=rng, gaps=0.15)
    else:
        cv.pinnate(pts, 132, 15.0, MID * 0.9, TIP, rachis_w=7.0, start=0.05, count=62,
                   angle=1.0, droop=0.1, fold_dark=0.74, taper=0.5, rng=rng, gaps=0.02)
    return save_card(cv, name, "bottom")


def lobed_leaf(cv, base, tip, width, c0, c1, lobes=3, rng=None):
    """Deeply pinnatifid breadfruit leaf: a narrow central blade plus `lobes` finger lobes per
    side, each with its own midrib (all strictly inside the lobe polygons)."""
    base, tip = np.asarray(base, float), np.asarray(tip, float)
    axis = tip - base
    L = np.linalg.norm(axis)
    u = axis / L
    perp = np.array([-u[1], u[0]])
    cv.broad_leaf(base, tip, width * 0.42, c0, c1, shape="lance", veins=0)
    for k in range(lobes):
        t = 0.2 + 0.62 * k / max(1, lobes - 1)
        reach = width * 0.52 * (1.0 - 0.45 * abs(t - 0.45))
        for s in (-1, 1):
            j = 1.0 if rng is None else rng.uniform(0.9, 1.1)
            lb = base + axis * t
            lt = base + axis * (t + 0.17) + perp * s * reach * j
            cv.broad_leaf(lb, lt, width * 0.3, c0 * (0.92 if s < 0 else 1.0),
                          c1 * (0.92 if s < 0 else 1.0), shape="lance", veins=0, fold_dark=0.88)


def broadleaf_cluster(name="broadleaf_cluster.png", seed=2):
    rng = np.random.default_rng(seed)
    cv = lp.Canvas(512, 512, 4)
    c = np.array([256.0, 480.0])
    leaves = [(-2.45, 255, 175), (-0.69, 255, 175), (-2.0, 300, 190), (-1.14, 300, 190),
              (-1.57, 345, 200), (-2.8, 230, 150), (-0.34, 230, 150)]
    for i, (ang, L, W) in enumerate(leaves):
        d = np.array([math.cos(ang), math.sin(ang)])
        base = c + d * 18
        tip = c + d * L
        k = rng.uniform(0.9, 1.05)
        shade = 0.8 if i < 2 or i > 4 else 1.0
        lobed_leaf(cv, base, tip, W, DEEP2 * k * shade + MID * 0.0, SUN * k * shade, lobes=3, rng=rng)
        cv.blade(lp.bezier([c, (c + base) / 2, base], 6), np.full(6, 6.0), DEEP2, MID)
    return save_card(cv, name, None)


def twig_cluster(name, seed, n_twigs, leaves_per, leaf_len, leaf_w, dome=(0.46, 0.40),
                 flowers=0, c_lo=DEEP, c_hi=SUN, twig_c=DEEP2):
    """Dense leafy clump: twigs fan out from the bottom centre into a dome; leaves alternate
    along each twig, painted back (dark, small) to front (lighter). Optional 5-petal flowers."""
    rng = np.random.default_rng(seed)
    S = 512
    cv = lp.Canvas(S, S, 4)
    cen = np.array([S / 2, S * 0.52])
    # back fill: dark shaded inner leaves so the clump reads dense (no see-through twig fan)
    for k in range(int(n_twigs * leaves_per * 0.45)):
        a = rng.uniform(0, 2 * math.pi)
        r = math.sqrt(rng.random()) * 0.7
        p0 = cen + np.array([math.cos(a) * S * dome[0] * r, math.sin(a) * S * dome[1] * r])
        d = np.array([math.cos(a), math.sin(a)]) * 0.7 + np.array([0, -0.3])
        d /= np.linalg.norm(d)
        L = leaf_len * rng.uniform(0.8, 1.1)
        cv.broad_leaf(p0 - d * L * 0.5, p0 + d * L * 0.5, leaf_w, c_lo * 0.7, c_lo * 1.1,
                      shape="ovate", veins=0, n=12)
    items = []
    for t in range(n_twigs):
        a = rng.uniform(0, 2 * math.pi)
        r = rng.uniform(0.62, 1.0) * (0.8 if math.sin(a) > 0.3 else 1.0)  # flatter underside
        end = np.array([S / 2 + math.cos(a) * S * dome[0] * r,
                        S * 0.52 + math.sin(a) * S * dome[1] * r])
        start = cen + (end - cen) * rng.uniform(0.15, 0.4) + rng.uniform(-14, 14, 2)
        depth = rng.random()
        items.append((depth, start, end))
    items.sort(key=lambda it: it[0])
    for depth, c, end in items:
        mid = (c + end) / 2 + np.array([rng.uniform(-14, 14), rng.uniform(-14, 6)])
        twig = lp.bezier([c, mid, end], 16)
        cv.blade(twig, np.linspace(2.4, 1.2, 16), twig_c * 0.8, twig_c)
        nrm, tang = lp.normals_2d(twig)
        for k in range(leaves_per):
            t = 0.05 + 0.95 * (k + 0.5) / leaves_per
            i = min(15, int(t * 15))
            s = 1 if k % 2 else -1
            dirv = tang[i] * 0.55 + nrm[i] * s * 0.85 + np.array([0, rng.uniform(-0.2, 0.3)])
            dirv /= np.linalg.norm(dirv)
            L = leaf_len * rng.uniform(0.8, 1.15)
            base = twig[i]
            tip = base + dirv * L
            shade = 0.72 + 0.4 * depth + rng.uniform(-0.06, 0.06)
            cv.broad_leaf(base, tip, leaf_w * rng.uniform(0.85, 1.1), c_lo * shade,
                          lp.lerp(c_lo, c_hi, 0.55 + 0.45 * depth) * shade * 1.05,
                          shape="ovate", bend=s * rng.uniform(0.0, 0.12), veins=3 if L > 40 else 0,
                          n=14, vein_k=0.12)
        # terminal leaf
        cv.broad_leaf(end - (end - c) / np.linalg.norm(end - c) * 4, end + (end - c) / np.linalg.norm(end - c) * leaf_len * 0.9,
                      leaf_w, c_lo * (0.75 + 0.35 * depth), c_hi * (0.8 + 0.3 * depth), n=14, veins=0)
    for f in range(flowers):
        a = -math.pi / 2 + rng.uniform(-1.0, 1.0)
        r = rng.uniform(0.35, 0.8)
        fc = np.array([S / 2 + math.cos(a) * S * dome[0] * r * 0.9,
                       S * 0.52 + math.sin(a) * S * dome[1] * r * 0.9])
        R = rng.uniform(11, 14)
        petal_c = FLOWER_RED if f % 3 else FLOWER_GOLD
        rot = rng.uniform(0, 2 * math.pi)
        for p in range(5):
            pa = rot + 2 * math.pi * p / 5
            d = np.array([math.cos(pa), math.sin(pa)])
            cv.broad_leaf(fc, fc + d * R, R * 0.95, petal_c * 0.78, petal_c, shape="ovate",
                          veins=0, n=10, fold_dark=0.9)
        cv.ellipse(fc, R * 0.22, R * 0.22, lp.rgba(FLOWER_GOLD * 0.9 if f % 3 else FLOWER_RED * 0.7))
    return save_card(cv, name, None)


def banana_leaf(name="banana_leaf.png", seed=4, dead=False):
    """Paddle banana leaf filling the card: base (petiole) at the bottom, light midrib,
    fine parallel lateral veins (inside the blade), wind tears cut cleanly to alpha 0."""
    rng = np.random.default_rng(seed)
    W, H = 256, 1024
    cv = lp.Canvas(W, H, 4)
    pet = lp.bezier([(W / 2, H + 2), (W / 2, H - 40), (W / 2, H - 80)], 8)
    c_lo, c_hi, c_rib = (DEAD_DARK, DEAD2, DEAD2 * 1.05) if dead else (MID * 0.95, SUN, None)
    cv.blade(pet, np.linspace(14, 11, 8), DEAD_DARK if dead else DEEP2, c_lo)
    pts = lp.bezier([(W / 2, H - 80), (W / 2 + 3, H * 0.5), (W / 2, 10)], 60)
    t = np.linspace(0, 1, 60)
    prof = np.clip(np.minimum(t / 0.08, 1) * np.minimum((1 - t) / 0.1, 1), 0, 1) ** 0.55
    widths = (W - 14) * prof
    p, nrm, w = cv.blade(pts, widths, c_lo, c_hi, fold_dark=0.82, rib=0.0)
    # lateral veins: thin quads from the midrib angled toward the tip, ending inside the edge
    for k in range(6, 58, 2):
        for s in (-1, 1):
            hw = 0.9 * min(w[k], w[min(59, k + 3)])
            if hw < 6:
                continue
            a = p[k]
            b = p[min(59, k + 3)] + nrm[min(59, k + 3)] * s * hw
            dvec = b - a
            off = np.array([-dvec[1], dvec[0]]) / (np.linalg.norm(dvec) + 1e-9) * 0.45
            c = lp.lerp(c_lo, c_hi, k / 60) * (1.1 if s > 0 else 0.92)
            cv.poly([a + off, b + off, b - off, a - off], lp.rgba(c))
    # midrib on top (inside: narrower than the blade everywhere it is drawn)
    rib_w = np.minimum(np.linspace(9, 2.5, 60), widths * 0.25)
    if dead:
        cv.blade(pts[:56], rib_w[:56], c_rib, c_rib, fold_dark=0.95)
    else:
        cv.blade(pts[:56], rib_w[:56], lp.lerp(MID2, TIP, 0.5) * 1.15, TIP * 1.1, fold_dark=0.95)
    # wind tears: transparent slits from the margin toward the midrib along the vein direction
    for _ in range(22 if dead else 9):
        k = int(rng.integers(10, 52))
        s = rng.choice([-1, 1])
        hw = w[k]
        depth = rng.uniform(0.45, 0.85)
        a = p[k] + nrm[k] * s * (hw * (1 - depth))
        b = p[min(59, k + 3)] + nrm[min(59, k + 3)] * s * (w[min(59, k + 3)] + 6)
        dvec = b - a
        off = np.array([-dvec[1], dvec[0]]) / (np.linalg.norm(dvec) + 1e-9) * rng.uniform(0.8, 1.6)
        cv.poly([a, b + off, b - off], (0, 0, 0, 0))
    return save_card(cv, name, "bottom")


def strap_rosette(name, seed, n, length, width, c0, c1, droop=0.5, spread=1.25):
    """Long strap leaves fanning (and drooping) from the bottom centre."""
    rng = np.random.default_rng(seed)
    S = 512
    cv = lp.Canvas(S, S, 4)
    c = np.array([S / 2, S + 2.0])
    order = sorted(range(n), key=lambda i: -abs(i - (n - 1) / 2))
    for i in order:
        f = (i - (n - 1) / 2) / ((n - 1) / 2)
        a = -math.pi / 2 + f * spread + rng.uniform(-0.05, 0.05)
        L = length * rng.uniform(0.85, 1.05) * (1 - 0.25 * abs(f))
        d = np.array([math.cos(a), math.sin(a)])
        tip = c + d * L + np.array([0.0, droop * L * abs(f) ** 1.2])
        ctrl = c + d * L * 0.6
        pts = lp.bezier([c, ctrl, tip], 24)
        tt = np.linspace(0, 1, 24)
        wid = width * (1 - tt ** 1.5) + 0.3
        k = 0.8 + 0.25 * (1 - abs(f))
        cv.blade(pts, wid, c0 * k, c1 * k, fold_dark=0.78, rib=0.12, rib_frac=0.14)
    return save_card(cv, name, "bottom")


def bamboo_leaves(name="bamboo_leaves.png", seed=6):
    rng = np.random.default_rng(seed)
    S = 512
    cv = lp.Canvas(S, S, 4)
    for sp in range(17):
        x0 = rng.uniform(60, 450)
        y0 = rng.uniform(40, 120)
        x1 = x0 + rng.uniform(-60, 60)
        y1 = rng.uniform(360, 470)
        twig = lp.bezier([(x0, y0), ((x0 + x1) / 2 + rng.uniform(-30, 30), (y0 + y1) / 2), (x1, y1)], 20)
        cv.blade(twig, np.linspace(2.6, 1.4, 20), DEEP2, MID)
        nrm, tang = lp.normals_2d(twig)
        for k in range(14):
            i = int(2 + 17 * k / 13)
            s = 1 if k % 2 else -1
            dirv = nrm[i] * s * 0.75 + tang[i] * 0.65 + np.array([0, 0.25])
            dirv /= np.linalg.norm(dirv)
            L = rng.uniform(55, 85)
            depth = rng.random()
            cv.broad_leaf(twig[i], twig[i] + dirv * L, rng.uniform(10, 14),
                          MID * (0.8 + 0.25 * depth), lp.lerp(SUN, TIP, depth) * (0.85 + 0.2 * depth),
                          shape="lance", bend=s * 0.08, veins=0, n=14)
    return save_card(cv, name, None)


def fern_cap(name="fern_cap.png", seed=7):
    rng = np.random.default_rng(seed)
    S = 512
    cv = lp.Canvas(S, S, 4)
    n = 9
    order = sorted(range(n), key=lambda i: -abs(i - (n - 1) / 2))
    for i in order:
        f = (i - (n - 1) / 2) / ((n - 1) / 2)
        root = np.array([S / 2 + f * 8, S + 2.0])
        tip = np.array([S * (0.5 + 0.43 * f), S * (0.1 + 0.48 * abs(f) ** 1.3)])
        ctrl = np.array([S * (0.5 + 0.28 * f), S * (0.12 + 0.12 * abs(f))])
        pts = lp.bezier([root, ctrl, tip], 40)
        k = 0.8 + 0.3 * (1 - abs(f))
        cv.pinnate(pts, S * 0.085, S * 0.022, DEEP2 * k, SUN * k, rachis_w=2.4, start=0.12,
                   count=26, angle=1.05, droop=0.15, fold_dark=0.78, taper=0.55, rng=rng)
    return save_card(cv, name, "bottom")


# PALETTE.md sec. 3 mean targets (sRGB) for the tileable bark / stem / moss textures
OPAQUE_TARGET = {
    "palm_bark": (104, 92, 76),  # weathered fibrous grey-brown (#5B4E3F - #756857)
    "tree_bark": (100, 89, 75),  # same bark band for breadfruit / banyan / mangrove / pandanus
    "bamboo_culm": (98, 104, 60),  # olive-yellow culms (sat <= 52%)
    "banana_stem": (80, 96, 54),
    "moss": (54, 70, 36),
}


def save_opaque(name, rgb, height, strength=3.0):
    rgb = np.clip(rgb, 0, 1) * 255.0
    tgt = OPAQUE_TARGET.get(name)
    if tgt is not None:  # grade the mean onto the shared biome palette
        rgb = rgb * (np.array(tgt, float) / np.maximum(rgb.reshape(-1, 3).mean(0), 1e-3))
    Image.fromarray(np.clip(rgb, 0, 255).astype(np.uint8)).save(OUT / f"{name}_albedo.jpg",
                                                                quality=90)
    dx = (np.roll(height, -1, 1) - np.roll(height, 1, 1)) * 0.5
    dy = (np.roll(height, 1, 0) - np.roll(height, -1, 0)) * 0.5
    n = np.stack([-dx * strength, -dy * strength, np.ones_like(height)], -1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    Image.fromarray(((n * 0.5 + 0.5) * 255).astype(np.uint8)).save(OUT / f"{name}_n.png")
    print(f"  {name}_albedo.jpg / _n.png")


def palm_bark():
    h, w = 512, 256
    ys = np.arange(h)[:, None] / h
    xs = np.arange(w)[None, :] / w
    wav = spectral((h, w), 11, 2.4, 1, 10)
    rings = np.abs(np.sin(np.pi * (ys * 14 + 0.12 * wav)))  # leaf-scar rings
    ring = 1 - np.clip(rings * 2.6, 0, 1)
    cracks = (spectral((h, w), 12, 1.2, 8, 80) > 0.45).astype(float)
    cracks = ndimage.gaussian_filter(cracks, (3, 0.6), mode="wrap")
    tone = 0.55 + 0.2 * spectral((h, w), 13, 2.2, 2, 30) + 0.08 * spectral((h, w), 14, 1, 30)
    rgb = np.stack([tone * 0.62, tone * 0.56, tone * 0.47], -1)
    rgb *= (1 - 0.45 * ring)[..., None]
    rgb *= (1 - 0.3 * cracks)[..., None]
    lichen = np.clip(spectral((h, w), 15, 2.0, 3, 40) * 1.5 - 0.6, 0, 1)
    rgb = rgb * (1 - lichen[..., None] * 0.5) + np.array([0.62, 0.64, 0.52]) * lichen[..., None] * 0.5
    save_opaque("palm_bark", rgb, -ring * 1.2 - cracks * 0.6 + tone * 0.3)


def tree_bark():
    s = (512, 512)
    tone = 0.55 + 0.18 * spectral(s, 21, 2.2, 2, 30) + 0.06 * spectral(s, 22, 1.0, 40)
    streak = ndimage.gaussian_filter(spectral(s, 23, 1.0, 10), (6, 0.8), mode="wrap")
    rgb = np.stack([tone * 0.58, tone * 0.55, tone * 0.5], -1)
    rgb *= (1 + 0.25 * streak)[..., None]
    lent = (spectral(s, 24, 0.4, 60) > 0.6).astype(float)
    lent = ndimage.gaussian_filter(lent, (0.6, 2.0), mode="wrap")
    rgb *= (1 - 0.3 * lent)[..., None]
    moss = np.clip(spectral(s, 25, 2.2, 2, 20) * 1.6 - 0.5, 0, 1)
    rgb = rgb * (1 - moss[..., None] * 0.6) + np.array([0.24, 0.34, 0.14]) * moss[..., None] * 0.6
    lich = np.clip(spectral(s, 26, 1.8, 6, 60) * 1.8 - 0.9, 0, 1)
    rgb = rgb * (1 - lich[..., None] * 0.5) + np.array([0.72, 0.72, 0.64]) * lich[..., None] * 0.5
    save_opaque("tree_bark", rgb, streak * 0.8 - lent * 0.5 + moss * 0.4)


def bamboo_culm():
    h, w = 512, 256
    ys = np.arange(h)[:, None] / h * np.ones((1, w))
    node = np.exp(-((((ys * 2) % 1.0) - 0.5) ** 2) / 0.0006)
    tone = 0.6 + 0.12 * ndimage.gaussian_filter(spectral((h, w), 31, 1.0, 8), (12, 0.5), mode="wrap")
    rgb = np.stack([tone * 0.62, tone * 0.72, tone * 0.32], -1)
    yellow = np.clip(spectral((h, w), 32, 2.4, 1, 6) * 1.5, 0, 1)[..., None]
    rgb = rgb * (1 - 0.4 * yellow) + np.array([0.68, 0.62, 0.3]) * 0.4 * yellow
    rgb *= (1 - 0.45 * node)[..., None]
    rgb[..., 0] += 0.08 * node
    save_opaque("bamboo_culm", rgb, node * 1.5 + tone * 0.3)


def banana_stem():
    h, w = 512, 256
    st = ndimage.gaussian_filter(spectral((h, w), 41, 1.0, 6), (20, 0.7), mode="wrap")
    tone = 0.6 + 0.15 * st
    rgb = np.stack([tone * 0.5, tone * 0.66, tone * 0.32], -1)
    dry = np.clip(ndimage.gaussian_filter(spectral((h, w), 42, 1.6, 2, 30), (18, 2), mode="wrap") * 2 - 0.3, 0, 1)
    rgb = rgb * (1 - dry[..., None]) + np.array([0.5, 0.4, 0.24]) * dry[..., None]
    save_opaque("banana_stem", rgb, st + dry * 0.8)


def moss():
    s = (512, 512)
    n1 = spectral(s, 51, 2.2, 2, 30)
    n2 = spectral(s, 52, 0.8, 30)
    tone = 0.55 + 0.25 * n1 + 0.15 * n2
    rgb = np.stack([tone * 0.32, tone * 0.48, tone * 0.18], -1)
    dry = np.clip(spectral(s, 53, 2.0, 3, 40) * 1.6 - 0.5, 0, 1)[..., None]
    rgb = rgb * (1 - 0.4 * dry) + np.array([0.46, 0.44, 0.24]) * 0.4 * dry
    save_opaque("moss", rgb, n1 * 0.6 + n2 * 0.6)


def basalt_rock():
    """basalt_rock_{albedo.jpg,n.png,orm.png}: 512^2 copies of the TERRAIN volcanic_basalt set
    (src/textures/dublonisland/, generated by scripts/generate_textures.py) so the basalt outcrop
    columns carry exactly the ground's palette and joint pattern."""
    src = OUT.parents[2] / "src" / "textures" / "dublonisland"
    for kind, out, mode in (("albedo", "basalt_rock_albedo.jpg", "RGB"),
                            ("normal", "basalt_rock_n.png", "RGB"),
                            ("orm", "basalt_rock_orm.png", "RGB")):
        im = Image.open(src / f"volcanic_basalt_{kind}.png").convert(mode).resize((512, 512), Image.LANCZOS)
        if out.endswith(".jpg"):
            im.save(OUT / out, quality=92)
        else:
            im.save(OUT / out, optimize=True)
        print(f"  {out} (from terrain volcanic_basalt_{kind}.png)")


def main():
    print("cards")
    palm_frond("palm_frond.png", dead=False, seed=1)
    palm_frond("palm_frond_dead.png", dead=True, seed=9)
    broadleaf_cluster()
    twig_cluster("jungle_cluster.png", 3, 34, 9, 30, 15, dome=(0.44, 0.42))
    twig_cluster("mangrove_cluster.png", 5, 26, 7, 44, 20, dome=(0.45, 0.40), c_lo=DEEP2,
                 c_hi=SUN)
    banana_leaf()
    banana_leaf("banana_leaf_dead.png", seed=12, dead=True)
    strap_rosette("pandanus_rosette.png", 8, 30, 430, 17, MID * 0.9, TIP, droop=0.55, spread=1.15)
    bamboo_leaves()
    twig_cluster("hibiscus_bush.png", 10, 30, 8, 34, 20, dome=(0.45, 0.42), flowers=4,
                 c_lo=DEEP2, c_hi=SUN)
    fern_cap()
    bad = {k: v for k, v in CARDS.items() if not v["ok"]}
    if bad:
        raise SystemExit(f"alpha card margin / fringe check failed: {bad}")
    print("tileables")
    palm_bark()
    tree_bark()
    bamboo_culm()
    banana_stem()
    moss()
    basalt_rock()


if __name__ == "__main__":
    main()
