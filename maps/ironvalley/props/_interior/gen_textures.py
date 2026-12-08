#!/usr/bin/env python3
"""Generate the 100% original (procedural, CC0) textures shared by Iron Valley interior props.

pak0.pk3 has wood, steel and burlap but no wool, linen, enamel, painted-steel or stencil sheets,
so these are synthesised deterministically here. Every interior `build.py` embeds the ones it uses
(256 px JPEG, a few KB each). Outputs land in `textures/` (gitignored, regenerated on demand by
`interior_kit.py`). Markings are generic: plain field-grey / olive stencils and numbers, no brand
logos and no national insignia.

    python3 -I maps/ironvalley/props/_interior/gen_textures.py [--force]
"""

from __future__ import annotations

import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

OUT = Path(__file__).resolve().parent / "textures"
SIZE = 256
FONT_DIRS = ("/usr/share/fonts/truetype/dejavu", "/usr/share/fonts/TTF", "/usr/share/fonts/dejavu")


def font(size: int, *, serif: bool = False) -> ImageFont.ImageFont:
    name = "DejaVuSerif-Bold.ttf" if serif else "DejaVuSansCondensed-Bold.ttf"
    for d in FONT_DIRS:
        p = Path(d) / name
        if p.is_file():
            return ImageFont.truetype(str(p), size)
    return ImageFont.load_default()


def tiled_noise(rng: np.random.Generator, sigma: float, size: int = SIZE) -> np.ndarray:
    """Seamless band-limited noise in [-1, 1] (Gaussian filter in the frequency domain)."""
    white = rng.standard_normal((size, size))
    f = np.fft.fftfreq(size)
    fx, fy = np.meshgrid(f, f)
    g = np.exp(-(fx**2 + fy**2) * (sigma**2) * 2.0 * np.pi**2)
    n = np.real(np.fft.ifft2(np.fft.fft2(white) * g))
    n -= n.mean()
    return n / (np.abs(n).max() + 1e-9)


def to_img(rgb: np.ndarray) -> Image.Image:
    return Image.fromarray((np.clip(rgb, 0.0, 1.0) * 255.0 + 0.5).astype(np.uint8), "RGB")


def weave(size: int, period: int) -> np.ndarray:
    y, x = np.mgrid[0:size, 0:size]
    a = np.sin(2 * np.pi * x / period) * np.sin(2 * np.pi * y / period)
    return a


def wool(base, seed: int, *, fleck=0.0, weave_amt=0.05) -> Image.Image:
    rng = np.random.default_rng(seed)
    n = 0.10 * tiled_noise(rng, 18) + 0.06 * tiled_noise(rng, 3) + 0.05 * tiled_noise(rng, 0.8)
    w = weave_amt * weave(SIZE, 4)
    v = 1.0 + n + w
    rgb = np.stack([np.full((SIZE, SIZE), c) for c in base], -1) * v[..., None]
    if fleck:
        mask = rng.random((SIZE, SIZE)) < fleck
        rgb[mask] = rgb[mask] * 1.6 + 0.05
    return to_img(rgb)


def linen(base, seed: int) -> Image.Image:
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:SIZE, 0:SIZE]
    threads = 0.04 * np.sin(2 * np.pi * x / 2.0) + 0.04 * np.sin(2 * np.pi * y / 2.0)
    slubs = 0.05 * tiled_noise(rng, 1.0)
    stain = 0.07 * np.clip(tiled_noise(rng, 30), -1, 0)
    v = 1.0 + threads + slubs + stain
    return to_img(np.stack([np.full((SIZE, SIZE), c) for c in base], -1) * v[..., None])


def gingham(c1, c2, seed: int) -> Image.Image:
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:SIZE, 0:SIZE]
    band = 16
    bx = ((x // band) % 2).astype(float)
    by = ((y // band) % 2).astype(float)
    k = (bx + by) / 2.0  # 0 = white, 0.5 = mid, 1 = full colour
    a = np.array(c1)[None, None, :]
    b = np.array(c2)[None, None, :]
    rgb = b * (1 - k[..., None]) + a * k[..., None]
    rgb *= (1.0 + 0.04 * weave(SIZE, 2) + 0.05 * tiled_noise(rng, 20))[..., None]
    return to_img(rgb)


def blanket(base, stripe, seed: int) -> Image.Image:
    img = np.asarray(wool(base, seed, fleck=0.01), dtype=float) / 255.0
    y = np.arange(SIZE)
    s = ((y % 128) >= 96) & ((y % 128) < 106)
    img[s, :, :] = img[s, :, :] * 0.35 + np.array(stripe) * 0.65
    return to_img(img)


def canvas(base, seed: int) -> Image.Image:
    rng = np.random.default_rng(seed)
    v = 1.0 + 0.07 * weave(SIZE, 3) + 0.08 * tiled_noise(rng, 24) + 0.05 * tiled_noise(rng, 2)
    stain = 0.18 * np.clip(tiled_noise(rng, 40), -1, -0.2)
    rgb = np.stack([np.full((SIZE, SIZE), c) for c in base], -1) * (v + stain)[..., None]
    return to_img(rgb)


def painted_steel(base, seed: int, *, wear=0.06) -> Image.Image:
    rng = np.random.default_rng(seed)
    v = 1.0 + 0.05 * tiled_noise(rng, 30) + 0.03 * tiled_noise(rng, 2)
    rgb = np.stack([np.full((SIZE, SIZE), c) for c in base], -1) * v[..., None]
    chips = tiled_noise(rng, 2.5) > (1.0 - wear * 4)
    steel = np.array([0.20, 0.19, 0.18])
    rust = np.array([0.33, 0.18, 0.09])
    rgb[chips] = steel
    rusty = (tiled_noise(rng, 5) > 0.62) & (tiled_noise(rng, 20) > 0.1)
    rgb[rusty] = rgb[rusty] * 0.6 + rust * 0.4
    return to_img(rgb)


def enamel(seed: int) -> Image.Image:
    rng = np.random.default_rng(seed)
    base = np.array([0.86, 0.85, 0.80])
    v = 1.0 + 0.025 * tiled_noise(rng, 25)
    rgb = np.ones((SIZE, SIZE, 3)) * base * v[..., None]
    chips = tiled_noise(rng, 2.0) > 0.78
    rgb[chips] = np.array([0.10, 0.10, 0.12])
    return to_img(rgb)


def burlap(seed: int, base=(0.62, 0.52, 0.36)) -> np.ndarray:
    rng = np.random.default_rng(seed)
    v = 1.0 + 0.16 * weave(SIZE, 4) + 0.08 * tiled_noise(rng, 20) + 0.06 * tiled_noise(rng, 1.2)
    return np.stack([np.full((SIZE, SIZE), c) for c in base], -1) * v[..., None]


def stencil(bg: np.ndarray, lines, *, ink=(0.08, 0.08, 0.07), sizes=None, seed=0, border=False) -> Image.Image:
    """Stamp centred stencil text lines on `bg` with a slightly patchy ink coverage."""
    rng = np.random.default_rng(seed)
    mask = Image.new("L", (SIZE, SIZE), 0)
    d = ImageDraw.Draw(mask)
    sizes = sizes or [40] * len(lines)
    total = sum(sizes) + 10 * (len(lines) - 1)
    y = (SIZE - total) // 2
    for text, sz in zip(lines, sizes):
        f = font(sz)
        w = d.textlength(text, font=f)
        d.text(((SIZE - w) / 2, y), text, fill=255, font=f)
        y += sz + 10
    if border:
        d.rectangle((14, 14, SIZE - 15, SIZE - 15), outline=255, width=6)
    m = np.asarray(mask.filter(ImageFilter.GaussianBlur(0.7)), dtype=float) / 255.0
    m *= np.clip(0.85 + 0.3 * tiled_noise(rng, 6), 0.0, 1.0)
    rgb = bg * (1 - m[..., None]) + np.array(ink) * m[..., None]
    return to_img(rgb)


def wood_paint(base, seed: int) -> np.ndarray:
    rng = np.random.default_rng(seed)
    y, x = np.mgrid[0:SIZE, 0:SIZE]
    grain = 0.06 * np.sin(2 * np.pi * (y / 9.0 + 0.6 * tiled_noise(rng, 20)))
    seams = (((y % 64) < 2)).astype(float) * -0.35
    v = 1.0 + grain + seams + 0.05 * tiled_noise(rng, 25)
    return np.stack([np.full((SIZE, SIZE), c) for c in base], -1) * v[..., None]


def clock_dial() -> Image.Image:
    img = Image.new("RGB", (SIZE, SIZE), (0, 0, 0))
    rng = np.random.default_rng(1944)
    base = np.ones((SIZE, SIZE, 3)) * np.array([0.88, 0.84, 0.72])
    base *= (1.0 + 0.04 * tiled_noise(rng, 20))[..., None]
    y, x = np.mgrid[0:SIZE, 0:SIZE]
    r = np.hypot(x - SIZE / 2 + 0.5, y - SIZE / 2 + 0.5) / (SIZE / 2)
    base *= np.clip(1.15 - 0.3 * r, 0.6, 1.0)[..., None]  # aged rim
    img = to_img(base)
    d = ImageDraw.Draw(img)
    c = SIZE / 2
    d.ellipse((6, 6, SIZE - 7, SIZE - 7), outline=(30, 26, 20), width=4)
    d.ellipse((30, 30, SIZE - 31, SIZE - 31), outline=(60, 52, 40), width=1)
    f = font(26, serif=True)
    numerals = ["XII", "I", "II", "III", "IIII", "V", "VI", "VII", "VIII", "IX", "X", "XI"]
    for i, t in enumerate(numerals):
        a = np.radians(i * 30 - 90)
        px, py = c + np.cos(a) * 92, c + np.sin(a) * 92
        w = d.textlength(t, font=f)
        d.text((px - w / 2, py - 15), t, fill=(25, 22, 18), font=f)
    for i in range(60):
        a = np.radians(i * 6)
        r0 = 112 if i % 5 else 106
        d.line((c + np.cos(a) * r0, c + np.sin(a) * r0, c + np.cos(a) * 118, c + np.sin(a) * 118), fill=(30, 26, 20), width=2)
    return img


def switchboard_panel() -> Image.Image:
    rng = np.random.default_rng(7)
    base = np.ones((SIZE, SIZE, 3)) * np.array([0.10, 0.10, 0.09])
    base *= (1.0 + 0.10 * tiled_noise(rng, 10))[..., None]
    img = to_img(base)
    d = ImageDraw.Draw(img)
    f = font(11)
    for row in range(4):
        y0 = 18 + row * 58
        d.rectangle((10, y0, SIZE - 10, y0 + 12), fill=(200, 192, 170))
        for col in range(10):
            x = 22 + col * 23
            d.text((x - 4, y0), str(row * 10 + col + 1), fill=(20, 20, 20), font=f)
            d.ellipse((x - 7, y0 + 20, x + 7, y0 + 34), fill=(150, 118, 52))  # brass jack
            d.ellipse((x - 3, y0 + 24, x + 3, y0 + 30), fill=(10, 10, 10))
            d.rectangle((x - 5, y0 + 40, x + 5, y0 + 48), fill=(25, 25, 25), outline=(120, 100, 50))  # drop shutter
    return img


def scale_beam() -> Image.Image:
    rng = np.random.default_rng(11)
    base = np.ones((SIZE, SIZE, 3)) * np.array([0.20, 0.27, 0.22])
    base *= (1.0 + 0.06 * tiled_noise(rng, 20))[..., None]
    img = to_img(base)
    d = ImageDraw.Draw(img)
    f = font(14)
    d.rectangle((8, 96, SIZE - 8, 160), fill=(200, 190, 160))
    for i in range(0, 11):
        x = 14 + i * 22.8
        d.line((x, 96, x, 118 if i % 5 == 0 else 108), fill=(20, 20, 20), width=2)
        d.text((x - 6, 128), f"{i*10}", fill=(20, 20, 20), font=f)
    d.text((70, 30), "1 : 10", fill=(190, 180, 150), font=font(36))
    return img


def main() -> None:
    force = "--force" in sys.argv
    OUT.mkdir(parents=True, exist_ok=True)
    olive_wood = wood_paint((0.33, 0.33, 0.22), 5)
    grey_wood = wood_paint((0.36, 0.38, 0.34), 6)
    jobs = {
        "wool_fieldgrey": lambda: wool((0.32, 0.34, 0.30), 1),
        "wool_olive": lambda: wool((0.36, 0.33, 0.21), 2),
        "wool_brown": lambda: wool((0.30, 0.22, 0.15), 3, fleck=0.01),
        "tweed_dark": lambda: wool((0.22, 0.22, 0.24), 4, fleck=0.03),
        "wool_shawl": lambda: wool((0.45, 0.16, 0.12), 5, weave_amt=0.12),
        "wool_blackout": lambda: wool((0.06, 0.06, 0.065), 6, weave_amt=0.08),
        "blanket_grey": lambda: blanket((0.38, 0.37, 0.34), (0.12, 0.12, 0.13), 7),
        "linen_white": lambda: linen((0.80, 0.78, 0.71), 8),
        "linen_stripe": lambda: blanket((0.80, 0.78, 0.71), (0.28, 0.34, 0.52), 9),
        "gingham_red": lambda: gingham((0.62, 0.12, 0.10), (0.86, 0.84, 0.78), 10),
        "canvas_olive": lambda: canvas((0.36, 0.34, 0.22), 11),
        "canvas_khaki": lambda: canvas((0.55, 0.49, 0.36), 12),
        "leather_brown": lambda: painted_steel((0.28, 0.17, 0.10), 13, wear=0.03),
        "paint_fieldgrey": lambda: painted_steel((0.33, 0.35, 0.32), 14),
        "paint_olive": lambda: painted_steel((0.30, 0.30, 0.19), 15),
        "paint_black": lambda: painted_steel((0.08, 0.08, 0.08), 16, wear=0.04),
        "paint_green": lambda: painted_steel((0.17, 0.25, 0.19), 17),
        "enamel_white": lambda: enamel(18),
        "burlap_plain": lambda: to_img(burlap(19)),
        "sack_mehl": lambda: stencil(burlap(20, (0.70, 0.64, 0.50)), ["MEHL", "50 kg", "Nr. 117"], sizes=[64, 36, 26], ink=(0.20, 0.17, 0.12), seed=20),
        "sack_roggen": lambda: stencil(burlap(21), ["ROGGEN", "75 kg"], sizes=[52, 36], ink=(0.25, 0.10, 0.08), seed=21),
        "crate_spreng": lambda: stencil(olive_wood, ["SPRENG-", "MITTEL", "VORSICHT", "3 kg  Nr 24"], sizes=[44, 44, 30, 22], ink=(0.85, 0.80, 0.62), seed=22, border=True),
        "crate_shell": lambda: stencil(grey_wood, ["10,5 cm", "Gr. 38", "2 Stck"], sizes=[46, 40, 30], ink=(0.10, 0.10, 0.09), seed=23),
        "ammo_box_stencil": lambda: stencil(np.asarray(painted_steel((0.31, 0.33, 0.29), 24), float) / 255.0, ["7,92", "300 Patr."], sizes=[56, 34], ink=(0.85, 0.82, 0.70), seed=24),
        "clock_dial": clock_dial,
        "switchboard_panel": switchboard_panel,
        "scale_beam": scale_beam,
    }
    for name, fn in jobs.items():
        out = OUT / f"{name}_albedo.jpg"
        if out.is_file() and not force:
            continue
        fn().save(out, quality=88, optimize=True)
        print(f"wrote {out.relative_to(OUT.parent)}")


if __name__ == "__main__":
    main()
