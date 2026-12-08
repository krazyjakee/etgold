"""Shared alpha-card leaf painter for Dublon Island grass cards and foliage leaf textures.

Every leaf / blade / frond is filled as a closed polygon built from its own centre line, and
every detail stroke (midrib, lateral veins, pinna ribs) is computed strictly inside that
polygon (narrower width profile, ends short of the tip), so no line can ever stick out of a
leaf. Shading is painted per segment (base -> tip gradient, one half of a folded blade darker).

`finish()` downsamples with premultiplied alpha, crushes alpha dust, forces a fully transparent
(alpha = 0) margin on every non-root edge, and bleeds the nearest opaque colour under every
transparent texel so mipmaps never fringe black / white.

Pure numpy + Pillow (+ scipy for the colour bleed). Coordinates are in final-texture pixels;
the canvas is supersampled internally.
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw
from scipy import ndimage


def hexc(h: str) -> np.ndarray:
    return np.array([int(h[i:i + 2], 16) for i in (1, 3, 5)], float)


def lerp(a, b, t):
    return np.asarray(a, float) * (1 - t) + np.asarray(b, float) * t


def rgba(c, k=1.0):
    return tuple(int(max(0, min(255, round(v * k)))) for v in c) + (255,)


def bezier(pts, n):
    """Polyline through a quadratic/cubic Bezier given 3 or 4 control points."""
    p = [np.asarray(q, float) for q in pts]
    t = np.linspace(0, 1, n)[:, None]
    if len(p) == 3:
        return (1 - t) ** 2 * p[0] + 2 * (1 - t) * t * p[1] + t ** 2 * p[2]
    return ((1 - t) ** 3 * p[0] + 3 * (1 - t) ** 2 * t * p[1] + 3 * (1 - t) * t ** 2 * p[2]
            + t ** 3 * p[3])


def normals_2d(pts):
    tang = np.gradient(pts, axis=0)
    tang /= np.linalg.norm(tang, axis=1, keepdims=True) + 1e-9
    return np.stack([-tang[:, 1], tang[:, 0]], 1), tang


class Canvas:
    def __init__(self, w: int, h: int, sup: int = 4):
        self.w, self.h, self.sup = w, h, sup
        self.img = Image.new("RGBA", (w * sup, h * sup), (0, 0, 0, 0))
        self.d = ImageDraw.Draw(self.img)

    def _xy(self, p):
        return (float(p[0]) * self.sup, float(p[1]) * self.sup)

    def poly(self, pts, col):
        if len(pts) >= 3:
            self.d.polygon([self._xy(p) for p in pts], fill=col)

    def ellipse(self, c, rx, ry, col):
        x, y = self._xy(c)
        self.d.ellipse([x - rx * self.sup, y - ry * self.sup, x + rx * self.sup,
                        y + ry * self.sup], fill=col)

    # ------------------------------------------------------------------------------------
    def blade(self, pts, widths, c_base, c_tip, *, fold_dark=0.82, rib=0.0, rib_frac=0.10,
              rib_end=0.88, shade_fn=None):
        """Filled ribbon along `pts` (N, 2) with full widths `widths` (N,). The left half is
        darkened by `fold_dark` (folded blade), colour runs c_base -> c_tip. Optional midrib
        (`rib` = brightness factor delta, e.g. +0.18 lighter, -0.2 darker) kept inside."""
        pts = np.asarray(pts, float)
        w = np.asarray(widths, float) * 0.5
        nrm, _ = normals_2d(pts)
        left = pts + nrm * w[:, None]
        right = pts - nrm * w[:, None]
        n = len(pts)
        for i in range(n - 1):
            t = (i + 0.5) / (n - 1)
            c = lerp(c_base, c_tip, t)
            if shade_fn is not None:
                c = c * shade_fn(t)
            self.poly([pts[i], left[i], left[i + 1], pts[i + 1]], rgba(c, fold_dark))
            self.poly([pts[i], pts[i + 1], right[i + 1], right[i]], rgba(c, 1.0))
        if rib:
            m = max(2, int(n * rib_end))
            rw = w[:m] * rib_frac
            rl = pts[:m] + nrm[:m] * rw[:, None]
            rr = pts[:m] - nrm[:m] * rw[:, None]
            for i in range(m - 1):
                t = (i + 0.5) / (n - 1)
                c = lerp(c_base, c_tip, t) * (1.0 + rib)
                self.poly([rl[i], rl[i + 1], rr[i + 1], rr[i]], rgba(c))
        return pts, nrm, w

    def broad_leaf(self, base, tip, width, c_base, c_tip, *, shape="ovate", bend=0.0,
                   n=28, veins=7, vein_k=0.16, fold_dark=0.86, lobe=0.0, tear=None, rng=None):
        """Broad leaf from petiole junction `base` to `tip`. shape: ovate | lance | paddle |
        sagittate (heart/arrow base lobes of size `lobe` * length behind the base)."""
        base = np.asarray(base, float)
        tip = np.asarray(tip, float)
        axis = tip - base
        L = np.linalg.norm(axis) + 1e-9
        u = axis / L
        perp = np.array([-u[1], u[0]])
        ctrl = base + axis * 0.5 + perp * bend * L
        pts = bezier([base, ctrl, tip], n)
        t = np.linspace(0, 1, n)
        if shape == "lance":
            prof = np.sin(np.pi * np.clip(t, 0, 1)) ** 0.9 * (1 - 0.35 * t)
        elif shape == "paddle":
            prof = np.clip(np.minimum(t / 0.06, 1) * np.minimum((1 - t) / 0.12, 1), 0, 1) ** 0.6
        else:  # ovate / sagittate
            prof = np.sin(np.pi * np.clip(t, 0, 1) ** 0.8) ** 0.75
        widths = width * prof
        widths[0] = widths[0] if shape == "paddle" else width * 0.04
        widths[-1] = 0.0
        if tear is not None and rng is not None:  # banana wind tears: notch strips
            for _ in range(tear):
                k = rng.integers(3, n - 3)
                widths[k] *= rng.uniform(0.15, 0.4)
        p, nrm, w = self.blade(pts, widths, c_base, c_tip, fold_dark=fold_dark, rib=0.16,
                               rib_frac=0.07, rib_end=0.9)
        if shape == "sagittate" and lobe > 0:
            # two rounded basal lobes reaching back past the petiole junction
            for s in (-1, 1):
                lob = []
                for k in range(14):
                    a = k / 13
                    back = -lobe * L * math.sin(a * math.pi * 0.5)
                    side = s * width * 0.5 * (0.35 + 0.65 * math.sin(a * math.pi))
                    lob.append(base + u * back + perp * side)
                lob.append(base + u * (0.18 * L) + perp * s * width * 0.45)
                lob.append(base + u * (0.05 * L))
                self.poly(lob, rgba(lerp(c_base, c_tip, 0.1), fold_dark if s > 0 else 1.0))
        # lateral veins: from the midrib out toward the margin, kept within 78% of the local
        # half width of BOTH the start and end stations (so they can never cross the edge)
        if veins:
            for k in range(1, veins + 1):
                t0 = 0.1 + 0.75 * k / (veins + 1)
                i0 = int(t0 * (n - 1))
                i1 = min(n - 2, i0 + max(1, n // 10))
                hw = 0.78 * min(w[i0], w[i1])
                if hw < 1.0:
                    continue
                for s in (-1, 1):
                    a = p[i0]
                    b = p[i1] + nrm[i1] * s * hw
                    seg_n = (b - a)
                    ln = np.linalg.norm(seg_n) + 1e-9
                    off = np.array([-seg_n[1], seg_n[0]]) / ln * max(0.35, width * 0.006)
                    c = lerp(c_base, c_tip, t0) * (1 + vein_k) * (fold_dark if s > 0 else 1.0)
                    self.poly([a + off, b + off * 0.4, b - off * 0.4, a - off], rgba(c))
        return p

    def pinnate(self, pts, leaflet_len, leaflet_w, c_base, c_tip, *, rachis_w=2.0,
                start=0.08, count=28, angle=0.95, droop=0.25, fold_dark=0.8, taper=0.5,
                rng=None, gaps=0.0):
        """Pinnate frond (palm / fern): rachis along `pts`, lance leaflets on both sides.
        Leaflet length follows sin(pi t) so the frond tapers at both ends."""
        pts = np.asarray(pts, float)
        n = len(pts)
        nrm, tang = normals_2d(pts)
        self.blade(pts, np.full(n, rachis_w) * np.linspace(1, 0.35, n), lerp(c_base, (0, 0, 0), 0.1),
                   c_tip, fold_dark=0.9)
        for k in range(count):
            t = start + (1 - start) * (k + 0.5) / count
            i = min(n - 2, int(t * (n - 1)))
            Lk = leaflet_len * (math.sin(math.pi * min(1.0, t * 1.05)) ** 0.6) * (1 - taper * t ** 2)
            if Lk < 2:
                continue
            for s in (-1, 1):
                if rng is not None and gaps and rng.random() < gaps:
                    continue
                d = nrm[i] * s * math.sin(angle) + tang[i] * math.cos(angle)
                d /= np.linalg.norm(d) + 1e-9
                a = pts[i]
                ctrl = a + d * Lk * 0.55
                tip = a + d * Lk + np.array([0.0, droop * Lk])  # +y = image down
                lp = bezier([a, ctrl, tip], 8)
                lw = np.array([0.55, 0.9, 1.0, 0.95, 0.8, 0.6, 0.35, 0.0]) * leaflet_w
                jitter = 1.0 if rng is None else rng.uniform(0.9, 1.08)
                self.blade(lp, lw, lerp(c_base, c_tip, t * 0.6) * jitter,
                           lerp(c_base, c_tip, min(1, t * 0.6 + 0.4)) * jitter,
                           fold_dark=fold_dark if s < 0 else 1.0)

    # ------------------------------------------------------------------------------------
    def finish(self, out: Path, *, margin: int = 3, root_edge: str | None = "bottom",
               min_alpha: float = 0.06, report=True) -> dict:
        """Premultiplied BOX downsample, clean alpha, transparent margin on all non-root
        edges, colour bleed under transparent texels; save RGBA PNG."""
        a = np.asarray(self.img).astype(np.float64) / 255.0
        pm = np.concatenate([a[..., :3] * a[..., 3:4], a[..., 3:4]], -1)
        k = self.sup  # exact premultiplied box filter (Pillow's RGBA resize re-premultiplies)
        s = pm.reshape(self.h, k, self.w, k, 4).mean(axis=(1, 3))
        alpha = s[..., 3].copy()
        rgb = np.where(alpha[..., None] > 1e-4, s[..., :3] / np.maximum(alpha[..., None], 1e-4), 0)
        rgb = np.clip(rgb, 0, 1)
        alpha = np.where(alpha < min_alpha, 0.0, alpha)
        # margins (alpha = 0) on every non-root edge
        if margin:
            alpha[:margin, :] = 0.0 if root_edge != "top" else alpha[:margin, :]
            alpha[:, :margin] = 0.0 if root_edge != "left" else alpha[:, :margin]
            alpha[:, -margin:] = 0.0 if root_edge != "right" else alpha[:, -margin:]
            if root_edge != "bottom":
                alpha[-margin:, :] = 0.0
        # drop isolated specks (connected opaque blobs smaller than 3 texels)
        lab, nlab = ndimage.label(alpha > 0.0)
        if nlab:
            sizes = ndimage.sum(np.ones_like(alpha), lab, range(1, nlab + 1))
            small_ids = np.nonzero(sizes < 3)[0] + 1
            if len(small_ids):
                alpha[np.isin(lab, small_ids)] = 0.0
        solid = alpha > 0.5
        if not solid.any():
            solid = alpha > 0.0
        if solid.any():
            _, (iy, ix) = ndimage.distance_transform_edt(~solid, return_indices=True)
            rgb = np.where(solid[..., None], rgb, rgb[iy, ix])
        out_arr = np.concatenate([np.clip(rgb, 0, 1), alpha[..., None]], -1)
        Image.fromarray((out_arr * 255 + 0.5).astype(np.uint8), "RGBA").save(out, optimize=True)
        info = check_card(out, margin=min(2, margin), root_edge=root_edge)
        if report:
            print(f"  {out.name}: {self.w}x{self.h} coverage {float((alpha > 0.5).mean()):.2f} "
                  f"margins_ok={info['ok']}")
        return info


def check_card(path: Path, margin: int = 2, root_edge: str | None = "bottom") -> dict:
    """>= `margin` px fully transparent border on all non-root edges + no black/white fringe
    (RGB under alpha = 0 equals a bled foliage colour, never pure black / white)."""
    a = np.asarray(Image.open(path).convert("RGBA")).astype(int)
    al = a[..., 3]
    edges = {"top": al[:margin, :], "bottom": al[-margin:, :], "left": al[:, :margin],
             "right": al[:, -margin:]}
    bad = [k for k, v in edges.items() if k != root_edge and (v > 0).any()]
    trans = al == 0
    fringe = 0
    if trans.any():
        rgb = a[..., :3][trans]
        fringe = int(((rgb.max(1) < 8) | (rgb.min(1) > 247)).sum())
    return {"ok": not bad and fringe == 0, "bad_edges": bad, "fringe_texels": fringe}
