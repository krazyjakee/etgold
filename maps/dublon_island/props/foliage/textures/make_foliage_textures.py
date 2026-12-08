#!/usr/bin/env python3
"""Original (100% procedural) Micronesian foliage textures for the Dublon Island foliage kit.

Alpha cards (RGBA PNG, clean alpha, colours bled under transparent texels; card base = bottom):
  palm_frond.png (256x1024)       pinnate coconut frond, rachis on the centre line, base at v=0
  palm_frond_dead.png (256x1024)  dried brown hanging frond
  broadleaf_cluster.png (512^2)   deeply lobed breadfruit leaves radiating from the bottom centre
  jungle_cluster.png (512^2)      dense small-leaf banyan/fig foliage clump
  mangrove_cluster.png (512^2)    leathery oval mangrove leaf rosettes
  banana_leaf.png (256x1024)      single paddle banana leaf with midrib and wind tears
  pandanus_rosette.png (512^2)    serrated strap leaves fanning from the bottom centre
  bamboo_leaves.png (512^2)       lanceolate bamboo leaf sprays on twigs
  hibiscus_bush.png (512^2)       dense serrate hibiscus leaves with red flowers
  fern_cap.png (512^2)            fern fronds for mossy rock caps
Opaque tileable (albedo JPG + normal PNG):
  palm_bark, tree_bark, bamboo_culm, banana_stem, moss

Usage:  python3 -I maps/dublon_island/props/foliage/textures/make_foliage_textures.py
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw
from scipy import ndimage

OUT = Path(__file__).resolve().parent
SS = 4  # supersampling for cards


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


def finish_card(img: Image.Image, size, name):
    a = np.asarray(img).astype(float) / 255.0
    pm = np.concatenate([a[..., :3] * a[..., 3:4], a[..., 3:4]], -1)
    small = Image.fromarray((pm * 255).astype(np.uint8), "RGBA").resize(size, Image.BOX)
    s = np.asarray(small).astype(float) / 255.0
    alpha = s[..., 3]
    rgb = np.where(alpha[..., None] > 1e-3, s[..., :3] / np.maximum(alpha[..., None], 1e-3), 0)
    solid = alpha > 0.5
    if solid.any():
        _, (iy, ix) = ndimage.distance_transform_edt(~solid, return_indices=True)
        rgb = np.where(solid[..., None], rgb, rgb[iy, ix])
    alpha = np.where(alpha < 0.08, 0.0, alpha)
    out = np.concatenate([np.clip(rgb, 0, 1), alpha[..., None]], -1)
    Image.fromarray((out * 255 + 0.5).astype(np.uint8), "RGBA").save(OUT / name, optimize=True)
    print(f"  {name}: coverage {float((alpha > 0.5).mean()):.2f}")


def col(c, k=1.0, rng=None, var=0.0):
    if rng is not None and var:
        k *= 1 + rng.uniform(-var, var)
    return tuple(int(max(0, min(255, v * k))) for v in c) + (255,)


def leaf_poly(base, tip, width, shape="lance", n=16, bend=0.0):
    """Leaf outline from base to tip (pixel coords)."""
    b, t = np.array(base, float), np.array(tip, float)
    d = t - b
    L = np.linalg.norm(d) + 1e-9
    u = d / L
    nrm = np.array([-u[1], u[0]])
    left, right = [], []
    for k in range(n + 1):
        s = k / n
        if shape == "lance":
            w = math.sin(math.pi * min(1, s * 1.05)) ** 0.8 * (1 - 0.5 * s)
        elif shape == "oval":
            w = math.sin(math.pi * s) ** 0.6
        elif shape == "strap":
            w = (1 - s) ** 0.35 * min(1, s * 8)
        else:
            w = math.sin(math.pi * s)
        p = b + d * s + nrm * bend * L * math.sin(math.pi * s)
        left.append(tuple(p + nrm * w * width / 2))
        right.append(tuple(p - nrm * w * width / 2))
    return left + right[::-1]


# --------------------------------------------------------------------------------------------
# Cards
# --------------------------------------------------------------------------------------------
def palm_frond(name, dead=False, seed=1):
    W, H = 256 * SS, 1024 * SS
    img = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    base_c = (150, 120, 70) if dead else (96, 132, 44)
    tip_c = (176, 150, 96) if dead else (132, 164, 58)
    cx = W / 2
    n = 70
    for k in range(4, n):
        t = k / n
        y = H * (1 - t)  # v up the card
        length = W * 0.49 * math.sin(math.pi * min(1.0, 0.12 + t * 0.95)) ** 0.7 * (1.05 - 0.35 * t)
        for s in (-1, 1):
            ang = math.radians(58 + rng.normal(0, 4))  # leaflets sweep toward the tip
            droop = rng.uniform(0.0, 0.12)
            tip = (cx + s * length * math.sin(ang), y - length * math.cos(ang) * 0.75 + droop * length)
            c = tuple(np.array(base_c) * (1 - t) + np.array(tip_c) * t)
            poly = leaf_poly((cx + s * 3 * SS, y), tip, 13 * SS * (1 - 0.4 * t), "lance", n=10,
                             bend=s * 0.06)
            d.polygon(poly, fill=col(c, 1.0, rng, 0.12))
            d.line([(cx + s * 3 * SS, y), tip], fill=col(c, 1.25), width=max(1, SS))
            if not dead and rng.random() < 0.18:  # browned leaflet tip
                p = np.array(tip)
                q = np.array((cx, y)) + (p - np.array((cx, y))) * 0.82
                d.line([tuple(q), tuple(p)], fill=(150, 126, 70, 255), width=3 * SS)
    d.line([(cx, H), (cx, H * 0.03)], fill=col(base_c, 1.25), width=6 * SS)
    d.line([(cx, H), (cx, H * 0.6)], fill=col(base_c, 1.1), width=9 * SS)
    finish_card(img, (256, 1024), name)


def broadleaf_cluster(name="broadleaf_cluster.png", seed=2):
    S = 512 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    base = np.array((S / 2, S * 0.98))
    for i in range(7):
        ang = math.radians(-75 + i * 25 + rng.normal(0, 6))
        L = S * rng.uniform(0.48, 0.6)
        tip = base + np.array((math.sin(ang), -math.cos(ang))) * L
        u = (tip - base) / L
        nrm = np.array((-u[1], u[0]))
        c = np.array((44, 82, 30)) * rng.uniform(0.85, 1.15)
        # pinnatifid outline: deep lobes along both sides
        pts_l, pts_r = [], []
        for k in range(41):
            s = k / 40
            env = math.sin(math.pi * min(1, s * 1.1)) ** 0.7
            lobe = 0.55 + 0.45 * abs(math.sin(s * math.pi * 4.5))
            w = L * 0.32 * env * lobe
            p = base + u * L * s
            pts_l.append(tuple(p + nrm * w))
            pts_r.append(tuple(p - nrm * w))
        d.polygon(pts_l + pts_r[::-1], fill=col(c))
        d.polygon(pts_l[:30] + [tuple(base + u * L * 0.74)], fill=col(c, 1.12))
        d.line([tuple(base), tuple(tip)], fill=col(c, 1.6), width=3 * SS)
        for k in range(1, 5):
            s = k / 5.0 - 0.06
            p = base + u * L * s
            for sg in (-1, 1):
                q = p + nrm * sg * L * 0.26 + u * L * 0.1
                d.line([tuple(p), tuple(q)], fill=col(c, 1.4), width=2 * SS)
    finish_card(img, (512, 512), name)


def blob_cluster(name, seed, leaf_c, n_leaves, leaf_len, shape, flowers=0, width_k=0.45,
                 fill_c=None):
    S = 512 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    if fill_c is not None:  # dark under-layer of shadowed leaves so the clump reads solid
        for k in range(n_leaves // 2):
            r = abs(rng.normal(0, 0.16)) * S
            a = rng.uniform(0, 2 * math.pi)
            cx = S / 2 + r * math.cos(a)
            cy = S * 0.52 + r * math.sin(a) * 0.85
            ang = rng.uniform(0, 2 * math.pi)
            L = leaf_len * SS * rng.uniform(0.9, 1.4)
            base = (cx - math.cos(ang) * L / 2, cy - math.sin(ang) * L / 2)
            tip = (cx + math.cos(ang) * L / 2, cy + math.sin(ang) * L / 2)
            d.polygon(leaf_poly(base, tip, L * width_k * 1.2, shape, n=8),
                      fill=col(fill_c, 1.0, rng, 0.2))
    for i in range(n_leaves):
        r = abs(rng.normal(0, 0.24)) * S
        a = rng.uniform(0, 2 * math.pi)
        cx = S / 2 + r * math.cos(a)
        cy = S * 0.52 + r * math.sin(a) * 0.85
        if not (0.06 * S < cx < 0.94 * S and 0.06 * S < cy < 0.96 * S):
            continue
        ang = rng.uniform(0, 2 * math.pi)
        L = leaf_len * SS * rng.uniform(0.7, 1.2)
        base = (cx - math.cos(ang) * L / 2, cy - math.sin(ang) * L / 2)
        tip = (cx + math.cos(ang) * L / 2, cy + math.sin(ang) * L / 2)
        shade = 0.75 + 0.5 * (1 - cy / S) + rng.uniform(-0.12, 0.12)
        c = col(leaf_c, shade)
        d.polygon(leaf_poly(base, tip, L * width_k, shape, n=10), fill=c)
        d.line([base, tip], fill=col(leaf_c, shade * 1.25), width=max(1, SS))
    for i in range(flowers):
        cx, cy = S / 2 + rng.normal(0, S * 0.2), S * 0.45 + rng.normal(0, S * 0.18)
        R = S * rng.uniform(0.035, 0.05)
        for p in range(5):
            a = p * 2 * math.pi / 5 + rng.uniform(0, 0.4)
            d.ellipse([cx + math.cos(a) * R * 0.8 - R * 0.6, cy + math.sin(a) * R * 0.8 - R * 0.6,
                       cx + math.cos(a) * R * 0.8 + R * 0.6, cy + math.sin(a) * R * 0.8 + R * 0.6],
                      fill=col((200, 30, 34), 1.0, rng, 0.15))
        d.ellipse([cx - R * 0.25, cy - R * 0.25, cx + R * 0.25, cy + R * 0.25], fill=(230, 200, 60, 255))
        d.line([(cx, cy), (cx + R * 0.9, cy - R * 1.1)], fill=(240, 220, 90, 255), width=SS * 2)
    finish_card(img, (512, 512), name)


def banana_leaf(name="banana_leaf.png", seed=4):
    W, H = 256 * SS, 1024 * SS
    img = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    cx = W / 2
    pts_l, pts_r = [], []
    for k in range(61):
        s = k / 60
        env = min(1.0, s * 6) * (1 - s ** 6) ** 0.6
        w = W * 0.47 * env
        y = H * (1 - s)
        pts_l.append((cx - w, y))
        pts_r.append((cx + w, y))
    c = np.array((82, 136, 48))
    d.polygon(pts_l + pts_r[::-1], fill=col(c))
    d.polygon(pts_l + [(cx, 0), (cx, H)], fill=col(c, 0.88))
    for k in range(70):  # parallel lateral veins
        y = H * (0.04 + 0.94 * k / 70)
        for s in (-1, 1):
            d.line([(cx, y), (cx + s * W * 0.47, y - W * 0.12)], fill=col(c, 1.1), width=SS)
    # wind tears: thin transparent cuts from the edge toward the midrib
    for k in range(9):
        y = H * rng.uniform(0.15, 0.85)
        s = rng.choice((-1, 1))
        depth = W * rng.uniform(0.2, 0.42)
        d.polygon([(cx + s * W * 0.5, y - 2 * SS), (cx + s * W * 0.5, y + 2 * SS),
                   (cx + s * (W * 0.5 - depth), y - W * 0.06)], fill=(0, 0, 0, 0))
    # browned edge
    d.line(pts_l[10:], fill=(150, 130, 70, 255), width=3 * SS)
    d.line([(cx, H), (cx, H * 0.01)], fill=col(c, 1.45), width=8 * SS)
    finish_card(img, (256, 1024), name)


def strap_rosette(name, seed, c, n, spread_deg, length, width_px, serrate=True, drooping=0.3):
    S = 512 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    base = np.array((S / 2, S * 0.99))
    for i in range(n):
        ang = math.radians(rng.uniform(-spread_deg, spread_deg))
        L = S * length * rng.uniform(0.7, 1.0)
        mid = base + np.array((math.sin(ang), -math.cos(ang))) * L * 0.55
        droop = drooping * abs(math.sin(ang))
        tip = base + np.array((math.sin(ang) * 1.15, -math.cos(ang) + droop)) * L
        ctrl = [base, mid, tip]
        # quadratic curve outline
        pts = [ctrl[0] * (1 - t) ** 2 + 2 * ctrl[1] * (1 - t) * t + ctrl[2] * t * t
               for t in np.linspace(0, 1, 24)]
        left, right = [], []
        for k, p in enumerate(pts):
            t = k / 23
            q = pts[min(k + 1, 23)] - pts[max(k - 1, 0)]
            q = q / (np.linalg.norm(q) + 1e-9)
            nn = np.array((-q[1], q[0]))
            w = width_px * SS * (1 - t) ** 0.6 * 0.5
            jag = (1.6 if (serrate and k % 2) else 1.0)
            left.append(tuple(p + nn * w * jag))
            right.append(tuple(p - nn * w))
        cc = np.array(c) * rng.uniform(0.8, 1.15)
        d.polygon(left + right[::-1], fill=col(cc))
        d.line([tuple(p) for p in pts], fill=col(cc, 1.3), width=max(1, SS))
    finish_card(img, (512, 512), name)


def bamboo_leaves(name="bamboo_leaves.png", seed=6):
    S = 512 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    for spray in range(17):
        x0 = S * rng.uniform(0.1, 0.9)
        y0 = S * rng.uniform(0.25, 0.95)
        tw_ang = rng.uniform(-2.4, -0.7)
        twig = [(x0, y0)]
        for k in range(5):
            x0 += math.cos(tw_ang) * S * 0.05
            y0 += math.sin(tw_ang) * S * 0.05
            twig.append((x0, y0))
        d.line(twig, fill=(120, 116, 60, 255), width=2 * SS)
        for (px, py) in twig[1:]:
            for k in range(3):
                a = tw_ang + rng.uniform(-1.4, 1.4) + math.pi * 0.15
                L = S * rng.uniform(0.09, 0.15)
                tip = (px + math.cos(a) * L, py + math.sin(a) * L + L * 0.25)
                c = np.array((92, 140, 50)) * rng.uniform(0.75, 1.15)
                d.polygon(leaf_poly((px, py), tip, L * 0.17, "lance", n=10), fill=col(c))
    finish_card(img, (512, 512), name)


def fern_cap(name="fern_cap.png", seed=7):
    S = 512 * SS
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(seed)
    base = np.array((S / 2, S * 0.99))
    for i in range(11):
        ang = math.radians(-80 + 160 * i / 10 + rng.normal(0, 5))
        L = S * rng.uniform(0.55, 0.85)
        tip = base + np.array((math.sin(ang) * 1.1, -math.cos(ang) * 0.9 + 0.25 * abs(math.sin(ang)))) * L
        mid = base + (tip - base) * 0.5 + np.array((0, -L * 0.15))
        pts = [base * (1 - t) ** 2 + 2 * mid * (1 - t) * t + tip * t * t for t in np.linspace(0, 1, 30)]
        c = np.array((58, 104, 34)) * rng.uniform(0.85, 1.15)
        d.line([tuple(p) for p in pts], fill=col(c, 0.8), width=2 * SS)
        for k in range(3, 29):
            t = k / 29
            p = pts[k]
            q = pts[k + 1] - pts[k - 1]
            q = q / (np.linalg.norm(q) + 1e-9)
            nn = np.array((-q[1], q[0]))
            ll = L * 0.12 * math.sin(math.pi * min(1, t * 1.1)) ** 0.7
            for sg in (-1, 1):
                tipp = p + (nn * sg * 0.85 + q * 0.4) * ll
                d.polygon(leaf_poly(tuple(p), tuple(tipp), ll * 0.35, "lance", n=6), fill=col(c, 1.0 + 0.2 * t))
    finish_card(img, (512, 512), name)


# --------------------------------------------------------------------------------------------
# Opaque tileables
# --------------------------------------------------------------------------------------------
def save_opaque(name, rgb, height, strength=3.0):
    Image.fromarray((np.clip(rgb, 0, 1) * 255).astype(np.uint8)).save(OUT / f"{name}_albedo.jpg",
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


def main():
    print("cards")
    palm_frond("palm_frond.png", dead=False, seed=1)
    palm_frond("palm_frond_dead.png", dead=True, seed=9)
    broadleaf_cluster()
    blob_cluster("jungle_cluster.png", 3, (48, 88, 32), 520, 34, "oval", fill_c=(28, 52, 20))
    blob_cluster("mangrove_cluster.png", 5, (70, 104, 40), 300, 46, "oval", width_k=0.5,
                 fill_c=(34, 58, 24))
    banana_leaf()
    strap_rosette("pandanus_rosette.png", 8, (78, 116, 46), 34, 85, 0.62, 16, drooping=0.55)
    bamboo_leaves()
    blob_cluster("hibiscus_bush.png", 10, (56, 98, 36), 420, 40, "oval", flowers=9, width_k=0.6,
                 fill_c=(30, 56, 22))
    fern_cap()
    print("tileables")
    palm_bark()
    tree_bark()
    bamboo_culm()
    banana_stem()
    moss()


if __name__ == "__main__":
    main()
