#!/usr/bin/env python3
"""Generate the light car's 100% original textures (deterministic, seamlessly tileable).

- `paint_albedo.jpg` (512): weathered WWII dunkelgelb factory paint with field-applied
  feldgrau / olive spray camouflage, chipped edges showing dark steel, rust freckles, rain
  streaks and road dust.
- `olive_albedo.jpg` (256): worn olive-green painted steel for kit (jerry can).
- `seat_albedo.jpg` (256): tan leatherette seat covers with sewn pleats, creases and scuffs.

Periodic FFT-filtered noise keeps every layer tileable.

Usage: python3 maps/iron_valley/vehicles/light_car/make_textures.py
Writes into maps/iron_valley/vehicles/light_car/textures/.
"""

from __future__ import annotations

from pathlib import Path

import numpy as np
from PIL import Image

SIZE = 512
TEX_DIR = Path(__file__).resolve().parent / "textures"

DUNKELGELB = np.array([0.60, 0.51, 0.33])
FELDGRAU = np.array([0.35, 0.37, 0.31])
STEEL = np.array([0.17, 0.16, 0.14])
RUST = np.array([0.36, 0.22, 0.12])
DUST = np.array([0.66, 0.60, 0.49])
OLIVE = np.array([0.33, 0.35, 0.22])
LEATHER = np.array([0.53, 0.43, 0.30])
LEATHER_WORN = np.array([0.64, 0.56, 0.44])


def periodic_noise(
    rng: np.random.Generator, sigma: float, aniso: tuple[float, float] = (1.0, 1.0), size: int = SIZE
) -> np.ndarray:
    """Tileable Gaussian-filtered noise normalised to zero mean / unit std. `sigma` is the
    feature size in pixels; `aniso` stretches features along (x, y)."""
    white = rng.standard_normal((size, size))
    fy = np.fft.fftfreq(size)[:, None] * aniso[1]
    fx = np.fft.fftfreq(size)[None, :] * aniso[0]
    filt = np.exp(-2.0 * (np.pi * sigma) ** 2 * (fx * fx + fy * fy))
    out = np.real(np.fft.ifft2(np.fft.fft2(white) * filt))
    out -= out.mean()
    return out / (out.std() + 1e-9)


def smoothstep(e0: float, e1: float, x: np.ndarray) -> np.ndarray:
    t = np.clip((x - e0) / (e1 - e0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def save(rgb: np.ndarray, name: str) -> None:
    img = (np.clip(rgb, 0.0, 1.0) * 255.0 + 0.5).astype(np.uint8)
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    out = TEX_DIR / name
    Image.fromarray(img, "RGB").save(out, quality=90, optimize=True)
    print(out)


def scratches(rng: np.random.Generator, size: int, count: int) -> np.ndarray:
    """Short random strokes, wrapped so the tile stays seamless."""
    canvas = np.zeros((size, size))
    for _ in range(count):
        x0, y0 = rng.uniform(0, size, 2)
        ang = rng.uniform(0, np.pi)
        length = rng.uniform(6, 26)
        for t in np.linspace(0.0, 1.0, int(length * 2)):
            xi = int(x0 + np.cos(ang) * length * t) % size
            yi = int(y0 + np.sin(ang) * length * t) % size
            canvas[yi, xi] = max(canvas[yi, xi], rng.uniform(0.25, 0.6))
    return canvas


def make_paint() -> None:
    rng = np.random.default_rng(1943)

    # Camouflage: wavy bands from two octaves, sprayed edge (soft core + overspray speckle).
    camo_field = periodic_noise(rng, 34.0) * 0.8 + periodic_noise(rng, 12.0) * 0.28
    speckle = periodic_noise(rng, 0.9)
    camo = smoothstep(0.32, 0.58, camo_field + speckle * 0.07)
    overspray = smoothstep(0.05, 0.32, camo_field) * smoothstep(1.4, 2.2, speckle) * 0.35
    camo = np.clip(np.maximum(camo, overspray), 0.0, 1.0)

    rgb = DUNKELGELB[None, None, :] * (1.0 - camo[..., None]) + FELDGRAU[None, None, :] * camo[..., None]

    # Paint mottling, fine grain.
    mott = periodic_noise(rng, 18.0)
    grain = periodic_noise(rng, 0.7)
    rgb *= (1.0 + 0.06 * mott + 0.035 * grain)[..., None]

    # Vertical rain streaks / grime (v axis runs up the vehicle's sides).
    streak = periodic_noise(rng, 6.0, aniso=(0.25, 6.0))
    grime = smoothstep(0.8, 2.6, streak)
    rgb = rgb * (1.0 - 0.18 * grime[..., None]) + STEEL * 0.18 * grime[..., None] * 0.4

    # Road dust: low-frequency lightening.
    dust = smoothstep(0.4, 1.8, periodic_noise(rng, 40.0)) * 0.22
    rgb = rgb * (1.0 - dust[..., None]) + DUST * dust[..., None]

    # Chipped paint: clustered small chips showing dark primer/steel with a rust rim.
    chip_mask = periodic_noise(rng, 26.0)
    chip_n = periodic_noise(rng, 1.6)
    chips = (chip_n > 3.1 - 0.9 * smoothstep(0.6, 2.2, chip_mask)).astype(np.float64)
    rim = ((chip_n > 2.7 - 0.9 * smoothstep(0.6, 2.2, chip_mask)) & (chips < 0.5)).astype(np.float64)
    rgb = rgb * (1.0 - rim[..., None] * 0.55) + RUST * rim[..., None] * 0.55
    rgb = rgb * (1.0 - chips[..., None]) + STEEL * chips[..., None]

    # Rust freckles.
    freckle = (periodic_noise(rng, 0.8) > 3.3).astype(np.float64) * 0.5
    rgb = rgb * (1.0 - freckle[..., None]) + RUST * freckle[..., None]

    # Fine scratches: short random strokes (wrapped so the tile stays seamless).
    canvas = scratches(rng, SIZE, 140)
    rgb = rgb * (1.0 - canvas[..., None] * 0.5) + (STEEL * 0.9) * canvas[..., None] * 0.5
    save(rgb, "paint_albedo.jpg")


def make_olive() -> None:
    n = 256
    rng = np.random.default_rng(1944)
    rgb = np.broadcast_to(OLIVE, (n, n, 3)).copy()
    rgb *= (1.0 + 0.07 * periodic_noise(rng, 14.0, size=n) + 0.04 * periodic_noise(rng, 0.7, size=n))[..., None]
    streak = smoothstep(0.8, 2.6, periodic_noise(rng, 5.0, aniso=(0.25, 6.0), size=n))
    rgb *= (1.0 - 0.2 * streak)[..., None]
    chip_n = periodic_noise(rng, 1.4, size=n)
    chips = (chip_n > 2.7).astype(np.float64)
    rgb = rgb * (1.0 - chips[..., None]) + STEEL * chips[..., None]
    canvas = scratches(rng, n, 60)
    rgb = rgb * (1.0 - canvas[..., None] * 0.4) + (STEEL * 1.4) * canvas[..., None] * 0.4
    save(rgb, "olive_albedo.jpg")


def make_seat() -> None:
    n = 256
    rng = np.random.default_rng(1945)
    x = np.arange(n)[None, :].repeat(n, 0).astype(np.float64)
    # Four sewn pleats per tile: rounded bulge shading + dark stitched seam.
    phase = (x % (n / 4)) / (n / 4)
    bulge = np.sin(phase * np.pi) ** 0.6
    seam = np.exp(-((np.minimum(phase, 1.0 - phase) * (n / 4)) / 1.3) ** 2)
    rgb = np.broadcast_to(LEATHER, (n, n, 3)).copy()
    rgb *= (0.68 + 0.36 * bulge)[..., None]
    rgb *= (1.0 - 0.45 * seam)[..., None]
    # Leather grain, creases along the pleats, worn lighter scuffs, grime.
    rgb *= (1.0 + 0.05 * periodic_noise(rng, 0.8, size=n) + 0.06 * periodic_noise(rng, 10.0, size=n))[..., None]
    crease = smoothstep(1.2, 2.6, periodic_noise(rng, 3.0, aniso=(1.0, 0.5), size=n))
    rgb *= (1.0 - 0.10 * crease)[..., None]
    scuff = smoothstep(0.9, 2.2, periodic_noise(rng, 16.0, size=n)) * 0.35
    rgb = rgb * (1.0 - scuff[..., None]) + LEATHER_WORN * scuff[..., None]
    save(rgb, "seat_albedo.jpg")


def main() -> None:
    make_paint()
    make_olive()
    make_seat()


if __name__ == "__main__":
    main()
