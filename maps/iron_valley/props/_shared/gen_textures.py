#!/usr/bin/env python3
"""Generate Iron Valley's shared, 100% original (procedural, CC0) building textures.

pak0.pk3 ships no red clay-tile roof or red brick, so these two materials are synthesized
deterministically here instead (every other building surface references stock W:ET textures by
VFS path). Outputs (512 x 512, seamless, compact JPEG so every building `.glb` that embeds them
stays small):

    textures/clay_roof_albedo.jpg / clay_roof_n.jpg   red clay plain-tile roof (Biberschwanz)
    textures/brick_red_albedo.jpg / brick_red_n.jpg   weathered red brick (stretcher bond)

Run from the repo root (numpy + Pillow); OpenGL normal maps are derived from the albedo:

    python3 -I maps/iron_valley/props/_shared/gen_textures.py
"""

from __future__ import annotations

from pathlib import Path

import numpy as np
from PIL import Image

SIZE = 512
OUT_DIR = Path(__file__).resolve().parent / "textures"


def tiled_noise(rng: np.random.Generator, size: int, sigma: float) -> np.ndarray:
    """Seamless (periodic) gaussian-filtered noise normalised to 0..1."""
    white = rng.standard_normal((size, size))
    fy = np.fft.fftfreq(size)[:, None]
    fx = np.fft.fftfreq(size)[None, :]
    kernel = np.exp(-2.0 * (np.pi * sigma) ** 2 * (fx * fx + fy * fy))
    field = np.real(np.fft.ifft2(np.fft.fft2(white) * kernel))
    field -= field.min()
    return field / max(field.max(), 1e-6)


def streaks(rng: np.random.Generator, size: int) -> np.ndarray:
    """Seamless vertical rain/soot streaks (noise stretched along Y), 0..1."""
    white = rng.standard_normal((size, size))
    fy = np.fft.fftfreq(size)[:, None]
    fx = np.fft.fftfreq(size)[None, :]
    kernel = np.exp(-2.0 * np.pi**2 * ((7.0 * fx) ** 2 + (70.0 * fy) ** 2))
    field = np.real(np.fft.ifft2(np.fft.fft2(white) * kernel))
    field -= field.min()
    return field / max(field.max(), 1e-6)


def weather(rgb: np.ndarray, rng: np.random.Generator, amount: float) -> np.ndarray:
    """W:ET-style grit: per-pixel speckle, soot streaks and a slight grey-brown desaturation."""
    speck = rng.standard_normal(rgb.shape[:2])
    rgb = rgb * (1.0 + 0.07 * amount * speck)[..., None]
    rgb = rgb * (1.0 - 0.16 * amount * (streaks(rng, rgb.shape[0]) - 0.5) * 2.0).clip(0.55, 1.2)[
        ..., None
    ]
    grey = rgb.mean(axis=-1, keepdims=True) * np.array([1.0, 0.92, 0.82])
    return rgb * (1.0 - 0.22 * amount) + grey * (0.22 * amount)


def clay_roof(seed: int = 1944) -> Image.Image:
    rng = np.random.default_rng(seed)
    rows, cols = 8, 6
    row_h = SIZE // rows
    tile_w = SIZE / cols
    y, x = np.mgrid[0:SIZE, 0:SIZE].astype(np.float64)
    row = (y // row_h).astype(int)
    fy = (y % row_h) / row_h  # 0 = top of the visible course, 1 = bottom (exposed) edge
    shift = np.where(row % 2 == 1, tile_w * 0.5, 0.0)
    xs = (x + shift) % SIZE
    col = (xs // tile_w).astype(int)
    fx = (xs % tile_w) / tile_w

    tile_id = row * cols + col
    hue = rng.uniform(-1.0, 1.0, rows * cols)[tile_id]
    val = rng.uniform(-1.0, 1.0, rows * cols)[tile_id]
    dark = (rng.uniform(0.0, 1.0, rows * cols) < 0.12)[tile_id]

    base = np.stack(
        [
            168.0 + 16.0 * hue + 14.0 * val,
            78.0 + 10.0 * hue + 10.0 * val,
            50.0 + 6.0 * val,
        ],
        axis=-1,
    )
    base = np.where(dark[..., None], base * np.array([0.78, 0.74, 0.76]), base)

    # Fine clay grain and broad weathering.
    grain = tiled_noise(rng, SIZE, 1.2) - 0.5
    broad = tiled_noise(rng, SIZE, 24.0) - 0.5
    base *= (1.0 + 0.30 * grain + 0.30 * broad)[..., None]

    # Rounded (beaver-tail) bottom edge: outside the curve shows the shadowed course below.
    edge_curve = 0.86 + 0.12 * np.sqrt(np.clip(1.0 - (2.0 * fx - 1.0) ** 2, 0.0, 1.0))
    below = fy > edge_curve
    # Overlap shadow just under the course above (top of each tile) and a lit lower lip.
    shade = 0.62 + 0.38 * np.clip(fy / 0.28, 0.0, 1.0)
    lip = np.clip((fy - (edge_curve - 0.07)) / 0.07, 0.0, 1.0) * (~below)
    shade = shade * (1.0 + 0.10 * lip)
    # Vertical joints between neighbouring tiles.
    joint = np.minimum(fx, 1.0 - fx) * tile_w
    shade *= np.where(joint < 1.5, 0.55, np.where(joint < 3.0, 0.8, 1.0))
    col_rgb = base * shade[..., None]
    col_rgb = np.where(below[..., None], base * 0.38, col_rgb)

    # Lichen / soot specks collecting on the lower edges.
    moss = tiled_noise(rng, SIZE, 2.0)
    speck = (moss > 0.80) & (fy > 0.55)
    col_rgb = np.where(
        speck[..., None], col_rgb * 0.55 + np.array([62.0, 66.0, 44.0]) * 0.45, col_rgb
    )
    col_rgb = weather(col_rgb, rng, 1.0)
    return Image.fromarray(np.clip(col_rgb, 0, 255).astype(np.uint8), "RGB")


def brick_red(seed: int = 1939) -> Image.Image:
    rng = np.random.default_rng(seed)
    rows, cols = 16, 4
    row_h = SIZE // rows
    brick_w = SIZE / cols
    mortar = 4.0
    y, x = np.mgrid[0:SIZE, 0:SIZE].astype(np.float64)
    row = (y // row_h).astype(int)
    py = y % row_h
    shift = np.where(row % 2 == 1, brick_w * 0.5, 0.0)
    xs = (x + shift) % SIZE
    col = (xs // brick_w).astype(int)
    px = xs % brick_w

    brick_id = row * cols + col
    v = rng.uniform(-1.0, 1.0, rows * cols)[brick_id]
    h = rng.uniform(-1.0, 1.0, rows * cols)[brick_id]
    burnt = (rng.uniform(0.0, 1.0, rows * cols) < 0.07)[brick_id]
    base = np.stack([142.0 + 18.0 * v + 8.0 * h, 66.0 + 10.0 * v, 48.0 + 8.0 * v], axis=-1)
    base = np.where(burnt[..., None], base * np.array([0.62, 0.58, 0.62]), base)
    grain = tiled_noise(rng, SIZE, 1.0) - 0.5
    broad = tiled_noise(rng, SIZE, 30.0) - 0.5
    base *= (1.0 + 0.25 * grain + 0.22 * broad)[..., None]

    in_mortar = (py < mortar) | (px < mortar)
    edge = np.minimum(np.minimum(py - mortar, row_h - py), np.minimum(px - mortar, brick_w - px))
    bevel = np.clip(edge / 3.0, 0.0, 1.0)
    rgb = base * (0.78 + 0.22 * bevel)[..., None]
    mortar_rgb = np.array([118.0, 110.0, 98.0]) * (0.85 + 0.3 * grain)[..., None]
    rgb = np.where(in_mortar[..., None], mortar_rgb, rgb)
    # Soot / rain staining.
    stain = tiled_noise(rng, SIZE, 40.0)
    rgb *= (0.86 + 0.18 * stain)[..., None]
    rgb = weather(rgb, rng, 0.9)
    return Image.fromarray(np.clip(rgb, 0, 255).astype(np.uint8), "RGB")


def normal_map(albedo: Image.Image, strength: float) -> Image.Image:
    """Seamless OpenGL (+Y up) tangent-space normal map from albedo luminance."""
    h = np.asarray(albedo.convert("L"), dtype=np.float64) / 255.0
    dx = (np.roll(h, -1, axis=1) - np.roll(h, 1, axis=1)) * 0.5 * strength
    dy = (np.roll(h, 1, axis=0) - np.roll(h, -1, axis=0)) * 0.5 * strength
    n = np.stack([-dx * 4.0, -dy * 4.0, np.ones_like(h)], axis=-1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    return Image.fromarray(np.clip((n * 0.5 + 0.5) * 255.0, 0, 255).astype(np.uint8), "RGB")


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    for name, image, strength in (
        ("clay_roof", clay_roof(), 1.6),
        ("brick_red", brick_red(), 1.4),
    ):
        image.save(OUT_DIR / f"{name}_albedo.jpg", quality=88, optimize=True)
        normal_map(image, strength).save(OUT_DIR / f"{name}_n.jpg", quality=92, optimize=True)
    print(f"wrote {OUT_DIR}")


if __name__ == "__main__":
    main()
