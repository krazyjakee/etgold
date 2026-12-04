#!/usr/bin/env python3
"""Deterministic generator for the Opel Blitz cab interior's 100% original seat leather texture.

Writes a tileable 512x512 buttoned (diamond-tufted) worn brown leather set:
`textures/leather_albedo.png` (sRGB), `textures/leather_n.png` (linear OpenGL normal) and
`textures/leather_orm.png` (linear R=AO, G=roughness, B=metallic).

One tile carries a 2x2 diamond button grid, so `build.py` maps it at 24 u/tile for a 12 u
(~37 cm) button pitch. Pure numpy + Pillow, fixed seed, no external inputs.

Usage:
    python3 crates/etgold-client/assets/vehicles/blitz_cab_interior/gen_textures.py
"""

from __future__ import annotations

from pathlib import Path

import numpy as np
from PIL import Image

SIZE = 512
OUT_DIR = Path(__file__).resolve().parent / "textures"


def tileable_noise(rng: np.random.Generator, size: int, cutoff: float, power: float) -> np.ndarray:
    """Periodic band-limited noise in [-1, 1] (FFT filtered white noise, so it tiles exactly)."""
    white = rng.standard_normal((size, size))
    f = np.fft.fftfreq(size)
    fx, fy = np.meshgrid(f, f)
    r = np.sqrt(fx * fx + fy * fy)
    filt = 1.0 / np.maximum(r, 1.0 / size) ** power
    filt[r > cutoff] = 0.0
    out = np.real(np.fft.ifft2(np.fft.fft2(white) * filt))
    out -= out.mean()
    return out / max(1e-6, np.abs(out).max())


def tuft_height(size: int) -> tuple[np.ndarray, np.ndarray]:
    """Height field of diamond tufting (puffy pillows between buttons) and a button mask."""
    v, u = np.meshgrid(np.arange(size) / size, np.arange(size) / size, indexing="ij")
    # Rotate the button lattice 45 degrees: buttons at (0,0), (0.5,0.5), (0.5,0), (0,0.5) + period.
    a = (u + v) * 2.0
    b = (u - v) * 2.0
    # Distance to the nearest pleat line (diamond grid through the buttons).
    da = np.abs(a - np.round(a))
    db = np.abs(b - np.round(b))
    pillow = np.abs(np.sin(np.pi * a) * np.sin(np.pi * b)) ** 0.45
    # Buttons sit on the lattice nodes (both distances small).
    node = np.sqrt(da * da + db * db)
    button = np.clip(1.0 - node / 0.07, 0.0, 1.0)
    dimple = np.clip(1.0 - node / 0.22, 0.0, 1.0) ** 2
    height = pillow - 0.55 * dimple + 0.35 * button**0.5
    return height, button


def normal_from_height(h: np.ndarray, strength: float) -> np.ndarray:
    dx = (np.roll(h, -1, axis=1) - np.roll(h, 1, axis=1)) * 0.5 * strength
    dy = (np.roll(h, -1, axis=0) - np.roll(h, 1, axis=0)) * 0.5 * strength
    # OpenGL convention: +Y up in texture space (image rows go down, so negate dy).
    n = np.stack([-dx, dy, np.ones_like(h)], axis=-1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    return n


def main() -> None:
    rng = np.random.default_rng(1942)
    OUT_DIR.mkdir(parents=True, exist_ok=True)

    height, button = tuft_height(SIZE)
    grain = tileable_noise(rng, SIZE, cutoff=0.5, power=0.35)
    mottle = tileable_noise(rng, SIZE, cutoff=0.04, power=1.6)
    cracks = tileable_noise(rng, SIZE, cutoff=0.25, power=0.9)
    crack_lines = np.clip(1.0 - np.abs(cracks) / 0.035, 0.0, 1.0)

    # Wear: puffy pillow tops are rubbed lighter, pleats collect grime.
    wear = np.clip(height, 0.0, 1.0) ** 2.2
    base = np.array([0.30, 0.185, 0.115])
    worn = np.array([0.47, 0.33, 0.21])
    grime = np.array([0.11, 0.07, 0.045])
    col = base[None, None, :] * (1.0 + 0.16 * mottle[..., None])
    col = col + (worn - base)[None, None, :] * (0.55 * wear * (0.6 + 0.4 * mottle))[..., None]
    pleat_dark = np.clip(1.0 - height, 0.0, 1.0) ** 3
    col = col * (1.0 - 0.55 * pleat_dark[..., None]) + grime * (0.25 * pleat_dark[..., None])
    col = col * (1.0 + 0.07 * grain[..., None])
    col = col * (1.0 - 0.35 * crack_lines[..., None] * wear[..., None])
    # Dark leather-covered buttons.
    col = col * (1.0 - 0.45 * button[..., None])
    albedo = np.clip(col, 0.0, 1.0)

    h_total = height + 0.04 * grain - 0.05 * crack_lines
    normal = normal_from_height(h_total, strength=SIZE / 40.0)

    ao = np.clip(0.55 + 0.45 * height, 0.0, 1.0)
    rough = np.clip(0.62 - 0.12 * wear + 0.05 * grain + 0.1 * pleat_dark, 0.35, 0.9)
    metal = np.zeros_like(ao)

    def save(arr: np.ndarray, name: str) -> None:
        Image.fromarray((np.clip(arr, 0.0, 1.0) * 255.0 + 0.5).astype(np.uint8), "RGB").save(
            OUT_DIR / name, optimize=True
        )

    save(albedo, "leather_albedo.png")
    save(normal * 0.5 + 0.5, "leather_n.png")
    save(np.stack([ao, rough, metal], axis=-1), "leather_orm.png")
    print(f"wrote leather textures to {OUT_DIR}")


if __name__ == "__main__":
    main()
