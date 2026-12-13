"""Generate 100% original textures for Norddal's 1940 railway Morse telegraph apparatus."""

from math import cos, pi, radians, sin, tau
from pathlib import Path
import numpy as np
from PIL import Image, ImageDraw, ImageFont

TEX_DIR = Path(__file__).resolve().parent / "textures"


def save_rgb(arr, name):
    Image.fromarray(np.clip(arr, 0, 255).astype("uint8")).save(TEX_DIR / name)


def generate():
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(19400419)

    size = 256
    yy, xx = np.mgrid[:size, :size]
    u = xx / size
    v = yy / size

    # 1. Dark oiled Nordic mahogany wood grain (warm reddish-brown with fine longitudinal fibers).
    fiber = (
        0.38 * np.sin(v * tau * 18.0 + 1.2 * np.sin(u * tau * 2.0))
        + 0.24 * np.sin(v * tau * 46.0 + 0.7 * np.cos(u * tau * 3.0))
        + 0.14 * np.sin(v * tau * 95.0)
        + rng.normal(0.0, 0.08, (size, size))
    )
    tm = np.clip(0.48 + 0.34 * fiber, 0.0, 1.0)[..., None]
    mahogany = np.array([56.0, 27.0, 18.0]) * (1.0 - tm) + np.array([124.0, 62.0, 38.0]) * tm
    save_rgb(mahogany, "mahogany.png")

    # 2. Weathered antique brushed brass.
    grain = rng.normal(0.0, 0.055, (size, size))
    brush = 0.07 * np.sin(u * tau * 42.0) + 0.04 * np.cos((u + v) * tau * 6.0)
    tb = np.clip(0.50 + grain + brush, 0.0, 1.0)[..., None]
    brass = np.array([116.0, 86.0, 44.0]) * (1.0 - tb) + np.array([212.0, 178.0, 108.0]) * tb
    save_rgb(brass, "aged_brass.png")

    # 3. Dark matte cast iron with fine casting pebble & subtle gunmetal edge wear.
    speckle = rng.normal(0.0, 0.075, (size, size))
    mottle = 0.06 * np.sin(u * tau * 5.0) * np.cos(v * tau * 7.0)
    ti = np.clip(0.45 + speckle + mottle, 0.0, 1.0)[..., None]
    iron = np.array([30.0, 34.0, 40.0]) * (1.0 - ti) + np.array([72.0, 78.0, 86.0]) * ti
    save_rgb(iron, "cast_iron.png")

    # 4. Lacquered fine copper electromagnet wire windings (tight horizontal wire strands).
    wires = 0.5 + 0.5 * np.sin(v * tau * 58.0)
    sheen = 0.5 + 0.5 * np.cos((u - 0.35) * tau)
    c_noise = rng.normal(0.0, 0.035, (size, size))
    tc = np.clip(0.18 + 0.52 * (wires ** 1.35) + 0.24 * sheen + c_noise, 0.0, 1.0)[..., None]
    copper = np.array([74.0, 28.0, 12.0]) * (1.0 - tc) + np.array([214.0, 108.0, 52.0]) * tc
    save_rgb(copper, "copper_coil.png")

    # 5. Vintage dark bakelite / ebonite (deep charcoal-espresso phenolic resin).
    tk = np.clip(0.42 + rng.normal(0.0, 0.04, (size, size)) + 0.08 * np.sin((u + v) * tau * 3.0), 0.0, 1.0)[..., None]
    bakelite = np.array([18.0, 17.0, 19.0]) * (1.0 - tk) + np.array([46.0, 42.0, 40.0]) * tk
    save_rgb(bakelite, "bakelite.png")

    # 6. Glazed off-white ceramic porcelain insulator.
    tp = np.clip(0.55 + rng.normal(0.0, 0.025, (size, size)) + 0.06 * np.cos(v * tau * 4.0), 0.0, 1.0)[..., None]
    porcelain = np.array([204.0, 198.0, 186.0]) * (1.0 - tp) + np.array([242.0, 238.0, 228.0]) * tp
    save_rgb(porcelain, "porcelain.png")

    # 7. Cream paper ticker tape with inked blue-black Morse dots & dashes ('NORDDAL').
    pt = np.clip(0.5 + rng.normal(0.0, 0.04, (size, size)) + 0.05 * np.sin(u * tau * 8.0), 0.0, 1.0)[..., None]
    paper = np.array([212.0, 196.0, 162.0]) * (1.0 - pt) + np.array([238.0, 226.0, 198.0]) * pt
    tape_img = Image.fromarray(np.clip(paper, 0, 255).astype("uint8"))
    tdraw = ImageDraw.Draw(tape_img)
    # Subtle faint ruled edges & Morse ink marks along horizontal rows.
    ink = "#243044"
    morse_seq = "-. --- .-. -.. -.. .- .-.."
    for row_y in (42, 106, 170, 232):
        tdraw.line((0, row_y - 18, size, row_y - 18), fill="#bfa982", width=1)
        tdraw.line((0, row_y + 18, size, row_y + 18), fill="#bfa982", width=1)
        x = 8 + (row_y % 23)
        for ch in morse_seq:
            if ch == ".":
                tdraw.rounded_rectangle((x, row_y - 4, x + 7, row_y + 4), radius=3, fill=ink)
                x += 13
            elif ch == "-":
                tdraw.rounded_rectangle((x, row_y - 4, x + 20, row_y + 4), radius=3, fill=ink)
                x += 26
            else:
                x += 10
            if x > size - 16:
                break
    tape_img.save(TEX_DIR / "paper_tape.png")

    # 7b. Coiled blank cream paper supply roll (concentric spiral layers on side face).
    c2 = size // 2
    rr = np.hypot(xx - c2, yy - c2) / (size * 0.5)
    rings = 0.5 + 0.5 * np.sin(rr * tau * 28.0)
    roll_t = np.clip(0.35 + 0.42 * rings + 0.14 * (1.0 - np.clip(rr, 0.0, 1.0)) + rng.normal(0.0, 0.035, (size, size)), 0.0, 1.0)[..., None]
    paper_roll = np.array([186.0, 168.0, 134.0]) * (1.0 - roll_t) + np.array([238.0, 226.0, 198.0]) * roll_t
    save_rgb(paper_roll, "paper_roll.png")

    # 8. Crisp 512x512 circular NSB railway line-current galvanometer dial.
    dsize = 512
    c = dsize // 2
    gy, gx = np.mgrid[:dsize, :dsize]
    r = np.hypot(gx - c, gy - c) / (dsize * 0.5)
    blend = np.clip(r * r, 0.0, 1.0)[..., None]
    dial_base = (
        np.array([246.0, 235.0, 202.0]) * (1.0 - blend)
        + np.array([204.0, 186.0, 148.0]) * blend
        + rng.normal(0.0, 2.5, (dsize, dsize, 1))
    )
    dimg = Image.fromarray(np.clip(dial_base, 0, 255).astype("uint8"))
    ddraw = ImageDraw.Draw(dimg)

    ink_dark = "#181a1e"
    ink_red = "#8f2c22"
    ink_muted = "#484034"
    ddraw.ellipse((14, 14, dsize - 14, dsize - 14), outline=ink_dark, width=6)
    ddraw.ellipse((28, 28, dsize - 28, dsize - 28), outline=ink_muted, width=3)

    # Graduated arc from -58 deg to +58 deg around top (12 o'clock = -90 deg in image coords).
    arc_r = 186
    arc_bbox = (c - arc_r, c + 44 - arc_r, c + arc_r, c + 44 + arc_r)
    ddraw.arc(arc_bbox, start=212, end=328, fill=ink_dark, width=7)
    pivot_y = c + 52
    for step in range(-30, 31, 5):
        ang = radians(-90.0 + step * 1.9)
        major = step % 10 == 0
        r0 = 166 if major else 180
        r1 = 208 if major else 200
        ddraw.line(
            (
                c + r0 * cos(ang),
                pivot_y + r0 * sin(ang),
                c + r1 * cos(ang),
                pivot_y + r1 * sin(ang),
            ),
            fill=ink_red if step == 0 else ink_dark,
            width=8 if major else 4,
        )

    font_num = ImageFont.truetype("DejaVuSerif-Bold.ttf", 30)
    font_sub = ImageFont.truetype("DejaVuSerif-Bold.ttf", 26)
    font_small = ImageFont.truetype("DejaVuSans-Bold.ttf", 22)
    for val, label in ((-30, "30"), (-20, "20"), (-10, "10"), (0, "0"), (10, "10"), (20, "20"), (30, "30")):
        ang = radians(-90.0 + val * 1.9)
        ddraw.text(
            (c + 136 * cos(ang), pivot_y + 136 * sin(ang)),
            label,
            fill=ink_red if val == 0 else ink_dark,
            font=font_num,
            anchor="mm",
        )

    ddraw.text((c, c - 4), "mA", fill=ink_dark, font=font_small, anchor="mm")
    ddraw.text((c, c + 100), "N · S · B", fill=ink_dark, font=font_sub, anchor="mm")
    ddraw.text((c, c + 134), "TELEGRAF", fill=ink_muted, font=font_small, anchor="mm")

    # Deflected needle (live pulse reading ~ +14 mA) & brass pivot cap.
    needle_ang = radians(-90.0 + 14.0 * 1.9)
    nx = c + 196 * cos(needle_ang)
    ny = pivot_y + 196 * sin(needle_ang)
    tx = c - 40 * cos(needle_ang)
    ty = pivot_y - 40 * sin(needle_ang)
    ddraw.line((tx, ty, nx, ny), fill=ink_dark, width=10)
    ddraw.ellipse((c - 18, pivot_y - 18, c + 18, pivot_y + 18), fill="#8e6c36", outline=ink_dark, width=4)
    dimg.save(TEX_DIR / "galvo_dial.png")


if __name__ == "__main__":
    generate()
