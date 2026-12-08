#!/usr/bin/env python3
"""Original (100% procedural) textures for the Dublon Island prop kit.

concrete_algae_{albedo.jpg,n.png,orm.png} (512^2, seamless): weathered board-formed Japanese
concrete with lime/emerald tropical algae and dark water streaks running down from the top of
the tile, used on tunnel portals (moss-stained headwalls, wing walls).

Usage:  python3 -I maps/dublon_island/props/textures/make_textures.py
"""

from __future__ import annotations

from pathlib import Path

import numpy as np
from PIL import Image
from scipy import ndimage

OUT = Path(__file__).resolve().parent
S = 512


def spectral(seed, beta, fmin=1.0, fmax=None):
    rng = np.random.default_rng(seed)
    fy = np.fft.fftfreq(S)[:, None] * S
    fx = np.fft.rfftfreq(S)[None, :] * S
    f = np.hypot(fx, fy)
    amp = np.where(f >= fmin, 1 / np.maximum(f, 1e-6) ** (beta / 2), 0)
    if fmax:
        amp *= np.exp(-(f / fmax) ** 2)
    out = np.fft.irfft2(amp * (rng.standard_normal(f.shape) + 1j * rng.standard_normal(f.shape)),
                        s=(S, S))
    out -= out.mean()
    return out / (np.abs(out).max() + 1e-9)


def main():
    ys = np.arange(S)[:, None] / S
    macro = spectral(1, 2.4, 2, 24)
    grain = spectral(2, 1.2, 12, 160)
    # board-form lines every 64 px (2 boards per 128-unit tile repeat at 4 px/u)
    board = (np.abs(((ys * 8) % 1.0) - 0.5) > 0.485).astype(float) * np.ones((1, S))
    board = ndimage.gaussian_filter(board, 1.4, mode="wrap") * 0.6
    board_tone = (np.floor(ys * 8) * 37 % 11) / 11.0 * np.ones((1, S))
    tone = 0.55 + 0.18 * macro + 0.08 * grain + 0.06 * (board_tone - 0.5)
    base = np.stack([tone * 0.92, tone * 0.91, tone * 0.86], -1)
    # vertical streaks: column noise stretched along Y (periodic)
    col = spectral(3, 1.4, 3, 90)[0:1, :]
    streak_len = np.clip(spectral(4, 2.6, 1, 8), -1, 1)
    wet = np.clip(0.5 * col + 0.35 * streak_len + 0.15 * spectral(5, 1.8, 4, 60), 0, 1)
    wet = ndimage.gaussian_filter(wet, (30, 1), mode="wrap")
    algae = np.clip(spectral(6, 2.6, 1, 10) * 1.6 + 0.45 * wet - 0.15, 0, 1)
    algae = ndimage.gaussian_filter(algae, (22, 1.5), mode="wrap")
    algae = np.clip(algae * 1.5 - 0.1, 0, 1)
    lime = np.array([0.46, 0.58, 0.22])
    emer = np.array([0.20, 0.38, 0.18])
    green = lime * (1 - algae[..., None]) * 0.6 + emer * algae[..., None]
    k = np.clip(algae * 1.3, 0, 0.85)[..., None]
    alb = base * (1 - k) + green * k
    alb *= (1 - 0.35 * np.clip(wet - 0.35, 0, 1))[..., None]
    alb *= (1 - 0.25 * board)[..., None]
    pits = (spectral(7, 0.4, 80) > 0.62).astype(float)
    alb *= (1 - 0.25 * pits)[..., None]
    Image.fromarray((np.clip(alb, 0, 1) * 255).astype(np.uint8)).save(
        OUT / "concrete_algae_albedo.jpg", quality=90)
    h = 0.5 * macro + 0.25 * grain - 0.6 * board - 0.4 * pits + 0.2 * algae
    dx = (np.roll(h, -1, 1) - np.roll(h, 1, 1)) * 0.5
    dy = (np.roll(h, 1, 0) - np.roll(h, -1, 0)) * 0.5
    n = np.stack([-dx * 3, -dy * 3, np.ones_like(h)], -1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    Image.fromarray(((n * 0.5 + 0.5) * 255).astype(np.uint8)).save(OUT / "concrete_algae_n.png")
    ao = np.clip(1 - 0.5 * board - 0.3 * pits, 0, 1)
    rough = np.clip(0.9 - 0.3 * wet - 0.15 * algae, 0.3, 1)
    orm = np.stack([ao, rough, np.zeros_like(ao)], -1)
    Image.fromarray((orm * 255).astype(np.uint8)).save(OUT / "concrete_algae_orm.png")
    print("wrote concrete_algae_{albedo.jpg,n.png,orm.png}")


if __name__ == "__main__":
    main()
