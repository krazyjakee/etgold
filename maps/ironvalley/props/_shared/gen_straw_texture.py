#!/usr/bin/env python3
"""Generate the 100% original seamless straw-bale texture used by the Iron Valley barn bales.

The stock `textures/props/hay` (128x128 dark tangled straw meant for alpha blending) reads as
visual noise on a solid bale, so the bales use this pale compressed-straw texture instead.

Run from the repo root (numpy + Pillow); writes `_shared/textures/straw_bale_albedo.jpg` and an
OpenGL normal map `straw_bale_n.jpg` (both gitignored, regenerate before building the barn):
    python3 -I maps/ironvalley/props/_shared/gen_straw_texture.py
"""

from __future__ import annotations

import math
import random
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

SIZE = 512
OUT = Path(__file__).resolve().parent / "textures"


def straw_albedo(seed: int = 1944) -> Image.Image:
    rng = random.Random(seed)
    # Dark packed straw between the strands.
    base = Image.new("RGB", (SIZE, SIZE), (104, 84, 46))
    img = base.copy()
    draw = ImageDraw.Draw(img)
    # Thousands of strands lying mostly along U (the bale's compression layers), drawn with
    # wrap-around copies so the tile is seamless.
    for layer in range(3):
        count = (1600, 2200, 900)[layer]
        for _ in range(count):
            x = rng.uniform(0, SIZE)
            y = rng.uniform(0, SIZE)
            length = rng.uniform(30, 170)
            angle = rng.gauss(0.0, 0.16) + (math.pi if rng.random() < 0.5 else 0.0)
            dx, dy = math.cos(angle) * length, math.sin(angle) * length
            tone = rng.uniform(0.0, 1.0)
            if layer == 0:  # deep, darker strands
                c = (int(120 + 40 * tone), int(98 + 34 * tone), int(52 + 20 * tone))
            elif layer == 1:  # main golden straw
                c = (int(170 + 55 * tone), int(140 + 50 * tone), int(72 + 40 * tone))
            else:  # sun-bleached highlights
                c = (int(214 + 30 * tone), int(192 + 32 * tone), int(124 + 40 * tone))
            width = rng.choice((1, 1, 2, 2, 3))
            for ox in (-SIZE, 0, SIZE):
                for oy in (-SIZE, 0, SIZE):
                    draw.line((x + ox, y + oy, x + dx + ox, y + dy + oy), fill=c, width=width)
    img = img.filter(ImageFilter.GaussianBlur(0.6))
    # Large-scale tonal variation (seamless: integer-period sines).
    arr = np.asarray(img).astype(np.float32)
    u = np.linspace(0, 2 * math.pi, SIZE, endpoint=False)
    uu, vv = np.meshgrid(u, u)
    tone = 1.0 + 0.07 * np.sin(2 * uu + 1.3) * np.cos(3 * vv + 0.4) + 0.05 * np.sin(5 * vv + 2.0)
    arr *= tone[..., None]
    return Image.fromarray(np.clip(arr, 0, 255).astype(np.uint8))


def normal_from_albedo(img: Image.Image, strength: float = 2.2) -> Image.Image:
    h = np.asarray(img.convert("L")).astype(np.float32) / 255.0
    dx = (np.roll(h, -1, axis=1) - np.roll(h, 1, axis=1)) * 0.5 * strength
    dy = (np.roll(h, -1, axis=0) - np.roll(h, 1, axis=0)) * 0.5 * strength
    n = np.stack((-dx, dy, np.ones_like(h)), axis=-1)  # OpenGL (+Y up)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    return Image.fromarray(((n * 0.5 + 0.5) * 255.0).astype(np.uint8))


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    albedo = straw_albedo()
    albedo.save(OUT / "straw_bale_albedo.jpg", quality=92)
    normal_from_albedo(albedo).save(OUT / "straw_bale_n.jpg", quality=92)
    print(f"wrote {OUT / 'straw_bale_albedo.jpg'} and straw_bale_n.jpg")


if __name__ == "__main__":
    main()
