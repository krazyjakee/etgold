"""Generate original textures for Norddal's railway fixture props (station_clock, bridge_lamp, wall_lamp)."""

from math import cos, pi, sin, tau
from pathlib import Path
import numpy as np
from PIL import Image, ImageDraw, ImageFont

TEX_DIR = Path(__file__).resolve().parent / "textures"


def generate():
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(194004)

    # 1. Crisp 512x512 circular NSB 1940 station clock dial (warm ivory enamel, Roman numerals).
    size = 512
    c = size // 2
    yy, xx = np.mgrid[:size, :size]
    r = np.hypot(xx - c, yy - c) / (size * 0.5)
    center_rgb = np.array([248.0, 234.0, 194.0])
    edge_rgb = np.array([208.0, 186.0, 146.0])
    blend = np.clip(r * r, 0.0, 1.0)[..., None]
    noise = rng.normal(0.0, 3.0, (size, size, 1))
    base = center_rgb * (1.0 - blend) + edge_rgb * blend + noise
    img = Image.fromarray(np.clip(base, 0, 255).astype("uint8"))
    draw = ImageDraw.Draw(img)

    ink = "#1a1c20"
    muted = "#3a352c"
    draw.ellipse((14, 14, size - 14, size - 14), outline=ink, width=6)
    draw.ellipse((26, 26, size - 26, size - 26), outline=ink, width=3)
    draw.ellipse((62, 62, size - 62, size - 62), outline=muted, width=2)
    draw.ellipse((158, 158, size - 158, size - 158), outline=muted, width=2)

    for m in range(60):
        ang = -pi / 2 + m * tau / 60.0
        r_out = 226
        r_in = 200 if m % 5 == 0 else 212
        w = 6 if m % 5 == 0 else 2
        draw.line(
            (c + r_in * cos(ang), c + r_in * sin(ang), c + r_out * cos(ang), c + r_out * sin(ang)),
            fill=ink,
            width=w,
        )

    num_font = ImageFont.truetype("DejaVuSerif-Bold.ttf", 38)
    sub_font = ImageFont.truetype("DejaVuSerif-Bold.ttf", 22)
    numerals = ["XII", "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI"]
    for i, label in enumerate(numerals):
        ang = -pi / 2 + i * tau / 12.0
        draw.text((c + 168 * cos(ang), c + 168 * sin(ang)), label, fill=ink, font=num_font, anchor="mm")

    draw.text((c, c - 64), "N · S · B", fill=muted, font=sub_font, anchor="mm")
    draw.text((c, c + 72), "NORDDAL", fill=muted, font=sub_font, anchor="mm")
    draw.ellipse((c - 10, c - 10, c + 10, c + 10), fill=ink)
    img.save(TEX_DIR / "clock_dial.png")

    # 2. Warm ribbed glass lantern texture.
    gsize = 256
    gy, gx = np.mgrid[:gsize, :gsize]
    u = gx / gsize
    v = gy / gsize
    ribs = 0.5 + 0.5 * np.sin(u * tau * 12.0)
    vert_glow = np.exp(-((v - 0.52) / 0.34) ** 2)
    patina = rng.normal(0.0, 0.03, (gsize, gsize))
    t = np.clip(0.32 + 0.56 * vert_glow + 0.12 * ribs + patina, 0.0, 1.0)
    glass = np.array([188.0, 108.0, 42.0]) * (1.0 - t[..., None]) + np.array([255.0, 224.0, 146.0]) * t[..., None]
    Image.fromarray(np.clip(glass, 0, 255).astype("uint8")).save(TEX_DIR / "lantern_glass.png")

    # 3. Dark riveted cast iron.
    isize = 256
    iy, ix = np.mgrid[:isize, :isize]
    grain = rng.normal(0.0, 0.06, (isize, isize))
    streaks = 0.05 * np.sin(iy * 0.25) + 0.04 * np.cos(ix * 0.19)
    ti = np.clip(0.45 + grain + streaks, 0.0, 1.0)
    iron = np.array([34.0, 40.0, 48.0]) * (1.0 - ti[..., None]) + np.array([76.0, 84.0, 94.0]) * ti[..., None]
    Image.fromarray(np.clip(iron, 0, 255).astype("uint8")).save(TEX_DIR / "cast_iron.png")

    # 4. Weathered antique brass.
    tb = np.clip(0.45 + grain * 1.1 - 0.06 * np.sin((ix + iy) * 0.12), 0.0, 1.0)
    brass = np.array([112.0, 78.0, 44.0]) * (1.0 - tb[..., None]) + np.array([204.0, 166.0, 102.0]) * tb[..., None]
    Image.fromarray(np.clip(brass, 0, 255).astype("uint8")).save(TEX_DIR / "aged_brass.png")

    # 5. Dark railway enamel shade.
    te = np.clip(0.45 + grain * 0.8, 0.0, 1.0)
    enamel = np.array([24.0, 46.0, 42.0]) * (1.0 - te[..., None]) + np.array([56.0, 86.0, 76.0]) * te[..., None]
    Image.fromarray(np.clip(enamel, 0, 255).astype("uint8")).save(TEX_DIR / "enamel_green.png")

    # 6. Snow dust cap.
    ts = np.clip(0.55 + grain * 0.9, 0.0, 1.0)
    snow = np.array([192.0, 206.0, 220.0]) * (1.0 - ts[..., None]) + np.array([228.0, 236.0, 242.0]) * ts[..., None]
    Image.fromarray(np.clip(snow, 0, 255).astype("uint8")).save(TEX_DIR / "snow_dust.png")


if __name__ == "__main__":
    generate()
