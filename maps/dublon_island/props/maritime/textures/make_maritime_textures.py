#!/usr/bin/env python3
"""Original textures for Dublon Island maritime / flag / objective props.

  flag_axis.jpg     crimson sunburst naval banner on white (Axis capture flag)
  flag_allies.jpg   navy blue banner with a white star and hoist stripe (Allied capture flag)
  flag_neutral.jpg  weathered white/tan cloth (neutral capture flag)
  plaque_kanji.jpg  carved vertical compound name plaque: 第四艦隊司令部 (4th Fleet HQ)
  cipher_cover.jpg  navy cloth codebook cover stamped 機密 (secret) and titled 暗号書

Kanji glyphs are rendered with the system Noto Serif CJK font (SIL Open Font License); the
resulting images are original artwork. Usage:
  python3 -I maps/dublon_island/props/maritime/textures/make_maritime_textures.py
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

OUT = Path(__file__).resolve().parent
FONT = "/usr/share/fonts/opentype/noto/NotoSerifCJK-Bold.ttc"


def cloth_noise(w, h, seed, amp=0.08):
    rng = np.random.default_rng(seed)
    n = rng.standard_normal((h // 8 + 2, w // 8 + 2))
    n = np.asarray(Image.fromarray(((n - n.min()) / (np.ptp(n) + 1e-9) * 255).astype(np.uint8)).resize((w, h), Image.BICUBIC)) / 255.0
    weave = (np.sin(np.arange(w)[None, :] * 1.7) * np.sin(np.arange(h)[:, None] * 1.9)) * 0.02
    return 1.0 + (n - 0.5) * amp * 2 + weave


def save(img: Image.Image, name, shade=None):
    a = np.asarray(img.convert("RGB")).astype(float) / 255.0
    if shade is not None:
        a = a * shade[..., None]
    Image.fromarray((np.clip(a, 0, 1) * 255).astype(np.uint8)).save(OUT / name, quality=90)
    print("  " + name)


def flag_axis():
    W, H = 512, 256
    img = Image.new("RGB", (W, H), (236, 232, 220))
    d = ImageDraw.Draw(img)
    cx, cy = W * 0.42, H * 0.5
    R = H * 2.0
    for k in range(16):  # alternating rays
        if k % 2:
            continue
        a0, a1 = 2 * math.pi * k / 16, 2 * math.pi * (k + 1) / 16
        d.polygon([(cx, cy), (cx + R * math.cos(a0), cy + R * math.sin(a0)), (cx + R * math.cos(a1), cy + R * math.sin(a1))],
                  fill=(176, 28, 34))
    r = H * 0.27
    d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=(176, 28, 34))
    d.rectangle([0, 0, 14, H], fill=(200, 196, 186))  # hoist sleeve
    save(img, "flag_axis.jpg", cloth_noise(W, H, 1))


def star(d, cx, cy, r, fill):
    pts = []
    for k in range(10):
        a = -math.pi / 2 + k * math.pi / 5
        rr = r if k % 2 == 0 else r * 0.4
        pts.append((cx + rr * math.cos(a), cy + rr * math.sin(a)))
    d.polygon(pts, fill=fill)


def flag_allies():
    W, H = 512, 256
    img = Image.new("RGB", (W, H), (28, 46, 96))
    d = ImageDraw.Draw(img)
    d.rectangle([0, 0, 64, H], fill=(230, 230, 224))
    d.rectangle([64, 0, 80, H], fill=(150, 30, 36))
    cx = W * 0.58  # WWII star-and-bar insignia: white bars either side of a white star
    d.rectangle([cx - 150, H / 2 - 26, cx + 150, H / 2 + 26], fill=(230, 230, 224))
    d.ellipse([cx - 78, H / 2 - 78, cx + 78, H / 2 + 78], fill=(28, 46, 96))
    star(d, cx, H / 2 + 5, 74, (230, 230, 224))
    d.rectangle([0, 0, 12, H], fill=(196, 194, 184))
    save(img, "flag_allies.jpg", cloth_noise(W, H, 2))


def flag_neutral():
    W, H = 512, 256
    img = Image.new("RGB", (W, H), (214, 204, 176))
    d = ImageDraw.Draw(img)
    rng = np.random.default_rng(3)
    for k in range(40):  # water stains & grime
        x, y = rng.uniform(0, W), rng.uniform(0, H)
        r = rng.uniform(10, 60)
        c = int(rng.uniform(150, 200))
        d.ellipse([x - r, y - r * 0.6, x + r, y + r * 0.6], fill=(c, int(c * 0.94), int(c * 0.78)))
    img = img.filter(ImageFilter.GaussianBlur(8))
    d = ImageDraw.Draw(img)
    for y in (60, 140, 220):
        d.line([(0, y), (W, y + 6)], fill=(170, 160, 132), width=3)
    d.rectangle([0, 0, 12, H], fill=(180, 172, 150))
    save(img, "flag_neutral.jpg", cloth_noise(W, H, 4, 0.12))


def plaque():
    W, H = 128, 512
    rng = np.random.default_rng(5)
    base = np.full((H, W), 0.42) + rng.normal(0, 0.03, (H, W))
    img = Image.fromarray((np.clip(base, 0, 1) * 255).astype(np.uint8)).convert("RGB")
    img = Image.merge("RGB", [ch.point(lambda v, k=k: int(v * k)) for ch, k in zip(img.split(), (0.95, 0.97, 0.92))])
    d = ImageDraw.Draw(img)
    d.rectangle([4, 4, W - 5, H - 5], outline=(70, 70, 66), width=4)
    font = ImageFont.truetype(FONT, 58, index=0)
    text = "第四艦隊司令部"
    y = 22
    for ch in text:
        d.text((W / 2 + 2, y + 2), ch, font=font, fill=(40, 40, 38), anchor="mt")  # carved shadow
        d.text((W / 2, y), ch, font=font, fill=(222, 218, 204), anchor="mt")
        y += 68
    img.save(OUT / "plaque_kanji.jpg", quality=92)
    print("  plaque_kanji.jpg")


def cipher_cover():
    S = 256
    img = Image.new("RGB", (S, S), (30, 40, 70))
    d = ImageDraw.Draw(img)
    d.rectangle([10, 10, S - 11, S - 11], outline=(170, 140, 70), width=3)
    f_big = ImageFont.truetype(FONT, 60, index=0)
    f_small = ImageFont.truetype(FONT, 34, index=0)
    d.text((S / 2, 70), "暗号書", font=f_small, fill=(196, 168, 90), anchor="mm")
    d.rectangle([60, 120, 196, 200], outline=(170, 30, 30), width=5)
    d.text((S / 2, 160), "機密", font=f_big, fill=(176, 34, 34), anchor="mm")
    save(img, "cipher_cover.jpg", cloth_noise(S, S, 6, 0.1))


if __name__ == "__main__":
    flag_axis()
    flag_allies()
    flag_neutral()
    plaque()
    cipher_cover()
