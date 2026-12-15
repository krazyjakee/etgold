#!/usr/bin/env python3
"""Original textures for the Dublon Island set-dressing props (../build_dressing.py).

  thatch.jpg        seamless layered pandanus / coconut-frond roof thatch (512^2)
  woven_mat.jpg     seamless plaited pandanus wall matting (256^2)
  tatami.jpg        seamless igusa rush tatami facing (256^2)
  signs_kanji.jpg   512^2 atlas: 8 whitewashed direction boards (256 x 64, top half) and
                    8 hanging shop kanban (64 x 256, bottom half)
  noren.jpg         indigo shop-door curtain with a white roundel crest (256 x 128)
  hinomaru.jpg      national flag, red disc on white cloth (256 x 170)
  chart_truk.jpg    stylised lagoon plotting chart with soundings and pencil marks (512 x 384)
  sake_komo.jpg     straw-matted sake cask wrap with brand character and rope bands (256 x 128)
  wreck_paint.jpg   scorched olive enamel over oxidized steel (512^2)
  glaze_brown/black.jpg  wheel-thrown stoneware wraps, foot to rim (512 x 256)
  burlap.jpg        seamless sun-bleached jute sandbag weave with coral-dust staining (256^2)
  palm_log.jpg      seamless weathered coconut-trunk bark: grey-brown fibre with leaf-scar bands (256^2)
  earth/sand/turf.jpg  256^2 copies of the map's terrain albedos (laterite mud, coral sand, jungle floor)

Pre-war horizontal signs read right to left and use the older character forms. Kanji glyphs
are rendered with the system Noto Serif CJK font (SIL Open Font License); the resulting
images are original artwork. Usage:
  python3 -I maps/dublonisland/props/dressing/textures/make_dressing_textures.py
"""

from __future__ import annotations

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

OUT = Path(__file__).resolve().parent
FONT = "/usr/share/fonts/opentype/noto/NotoSerifCJK-Bold.ttc"

# (text as read, ink colour).  Horizontal boards are drawn right to left.
BOARDS = [
    ("夏島町", (34, 30, 28)),          # Natsushima town
    ("海軍病院", (34, 30, 28)),        # naval hospital
    ("第四艦隊司令部", (34, 30, 28)),  # 4th Fleet headquarters
    ("水上機基地", (34, 30, 28)),      # seaplane base
    ("火氣嚴禁", (150, 30, 28)),       # no naked flames
    ("立入禁止", (150, 30, 28)),       # keep out
    ("防空壕", (34, 30, 28)),          # air-raid shelter
    ("重油置場", (34, 30, 28)),        # heavy oil store
]
KANBAN = [
    ("南洋貿易", (232, 224, 200), (52, 40, 30)),  # South Seas Trading Co.
    ("雜貨店", (36, 30, 26), (206, 196, 170)),    # general store
    ("清酒", (232, 224, 200), (40, 52, 80)),      # sake
    ("食堂", (36, 30, 26), (206, 196, 170)),      # canteen
    ("床屋", (232, 224, 200), (70, 42, 34)),      # barber
    ("氷", (170, 34, 30), (226, 222, 210)),       # shaved ice
    ("郵便局", (170, 34, 30), (214, 206, 184)),   # post office
    ("鰹節", (36, 30, 26), (190, 170, 130)),      # dried bonito
]


def tile_noise(w, h, seed, cell):
    """Smooth periodic value noise in 0..1."""
    rng = np.random.default_rng(seed)
    gw, gh = max(2, w // cell), max(2, h // cell)
    g = rng.random((gh, gw))
    g = np.pad(g, ((0, 1), (0, 1)), mode="wrap")
    ys = np.arange(h) / h * gh
    xs = np.arange(w) / w * gw
    y0, x0 = ys.astype(int), xs.astype(int)
    fy, fx = (ys - y0)[:, None], (xs - x0)[None, :]
    fy, fx = fy * fy * (3 - 2 * fy), fx * fx * (3 - 2 * fx)
    a, b = g[y0][:, x0], g[y0][:, x0 + 1]
    c, d = g[y0 + 1][:, x0], g[y0 + 1][:, x0 + 1]
    return (a * (1 - fx) + b * fx) * (1 - fy) + (c * (1 - fx) + d * fx) * fy


def save_rgb(arr, name, quality=90):
    Image.fromarray((np.clip(arr, 0, 1) * 255).astype(np.uint8)).save(OUT / name, quality=quality)
    print("  " + name)


def thatch():
    S = 512
    rng = np.random.default_rng(11)
    ys = np.arange(S)[:, None] / S
    courses = 4
    t = (ys * courses) % 1.0                         # 0 at the top of a course, 1 at its butt end
    strand = rng.random((1, S))
    strand = np.repeat(strand, S, 0)
    fine = np.asarray(Image.fromarray((rng.random((S, S // 4)) * 255).astype(np.uint8)).resize((S, S), Image.BILINEAR)) / 255.0
    # every course gets its own strand offsets so rows do not line up
    row = np.floor(ys * courses).astype(int)
    shift = np.take(rng.integers(0, S, courses), row[:, 0])
    cols = (np.arange(S)[None, :] + shift[:, None]) % S
    strand = np.take_along_axis(strand, cols, 1)
    tone = 0.50 + 0.20 * (strand - 0.5) + 0.10 * (fine - 0.5) + 0.10 * (tile_noise(S, S, 12, 64) - 0.5)
    tone *= 0.62 + 0.38 * t ** 0.6                   # shadowed under the course above
    tone *= 1.0 - 0.45 * np.clip((t - 0.93) / 0.07, 0, 1) * (strand > 0.35)  # ragged butt ends
    dry = tile_noise(S, S, 13, 96)[..., None]
    warm = np.array([0.62, 0.55, 0.36])
    grey = np.array([0.50, 0.47, 0.38])
    col = warm * dry + grey * (1 - dry)
    save_rgb(col[None, None, :].reshape(S, S, 3) * (tone[..., None] * 1.55), "thatch.jpg")


def woven_mat():
    S, n = 256, 8
    y, x = np.mgrid[0:S, 0:S]
    cell = S // n
    cx, cy = x // cell, y // cell
    over = (cx + cy) % 2 == 0                         # weft on top, else warp
    u, v = (x % cell) / cell, (y % cell) / cell
    along = np.where(over, u, v)
    across = np.where(over, v, u)
    tone = 0.56 + 0.10 * np.sin(across * math.pi) - 0.16 * (np.abs(along - 0.5) * 2) ** 3
    tone += 0.05 * np.sin(across * 26.0) + 0.06 * (tile_noise(S, S, 21, 32) - 0.5)
    tone -= 0.12 * ((across < 0.06) | (across > 0.94))
    col = np.stack([tone * 1.02, tone * 0.90, tone * 0.62], -1)
    save_rgb(col, "woven_mat.jpg")


def tatami():
    S = 256
    y, x = np.mgrid[0:S, 0:S]
    rng = np.random.default_rng(31)
    rush = 0.5 + 0.5 * np.sin(y * (2 * math.pi * 64 / S))          # fine rush rows
    bind = 0.5 + 0.5 * np.cos(x * (2 * math.pi * 8 / S))           # binding thread every 32 px
    tone = 0.60 + 0.07 * rush - 0.06 * bind ** 12 + 0.05 * (tile_noise(S, S, 32, 48) - 0.5)
    tone += 0.03 * (np.repeat(rng.random((S, 1)), S, 1) - 0.5)
    col = np.stack([tone * 0.98, tone * 1.00, tone * 0.70], -1)
    save_rgb(col, "tatami.jpg")


def weathered_board(w, h, base, seed, vertical=False):
    rng = np.random.default_rng(seed)
    grain = rng.random((h, 1)) if not vertical else rng.random((1, w))
    grain = np.repeat(grain, w, 1) if not vertical else np.repeat(grain, h, 0)
    grain = np.asarray(Image.fromarray((grain * 255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(0.8))) / 255.0
    tone = 0.92 + 0.14 * (grain - 0.5) + 0.12 * (tile_noise(w, h, seed + 1, 24) - 0.5)
    arr = np.array(base, float)[None, None, :] / 255.0 * tone[..., None]
    return Image.fromarray((np.clip(arr, 0, 1) * 255).astype(np.uint8))


def fit_font(text, max_w, max_h, vertical=False):
    n = len(text)
    size = int(min(max_h / n, max_w) * 0.98) if vertical else int(min(max_w / n, max_h) * 0.98)
    return ImageFont.truetype(FONT, size, index=0), size


def signs():
    atlas = Image.new("RGB", (512, 512), (120, 110, 90))
    for i, (text, ink) in enumerate(BOARDS):
        w, h = 256, 64
        img = weathered_board(w, h, (212, 204, 182), 40 + i)
        d = ImageDraw.Draw(img)
        d.rectangle([2, 2, w - 3, h - 3], outline=(96, 84, 66), width=2)
        font, size = fit_font(text, w - 28, h - 14)
        step = (w - 24) / len(text)
        for k, ch in enumerate(reversed(text)):       # right-to-left as painted before 1945
            d.text((12 + step * (k + 0.5), h / 2 + 1), ch, font=font, fill=ink, anchor="mm")
        img = img.filter(ImageFilter.GaussianBlur(0.35))
        atlas.paste(img, ((i % 2) * 256, (i // 2) * 64))
    for i, (text, ink, ground) in enumerate(KANBAN):
        w, h = 64, 256
        img = weathered_board(w, h, ground, 60 + i, vertical=True)
        d = ImageDraw.Draw(img)
        d.rectangle([2, 2, w - 3, h - 3], outline=tuple(int(c * 0.55) for c in ground), width=2)
        font, size = fit_font(text, w - 12, h - 28, vertical=True)
        size = min(size, 54)
        font = ImageFont.truetype(FONT, size, index=0)
        step = min((h - 24) / len(text), size * 1.18)
        y0 = h / 2 - step * (len(text) - 1) / 2
        for k, ch in enumerate(text):
            d.text((w / 2, y0 + step * k), ch, font=font, fill=ink, anchor="mm")
        img = img.filter(ImageFilter.GaussianBlur(0.35))
        atlas.paste(img, (i * 64, 256))
    atlas.save(OUT / "signs_kanji.jpg", quality=92)
    print("  signs_kanji.jpg")


def cloth(img, seed, amp=0.10):
    a = np.asarray(img.convert("RGB")).astype(float) / 255.0
    h, w = a.shape[:2]
    weave = 1.0 + 0.025 * np.sin(np.arange(w)[None, :] * 1.9) * np.sin(np.arange(h)[:, None] * 2.1)
    return a * (weave * (1.0 + amp * (tile_noise(w, h, seed, 32) - 0.5) * 2))[..., None]


def noren():
    W, H = 256, 128
    img = Image.new("RGB", (W, H), (30, 42, 78))
    d = ImageDraw.Draw(img)
    for k in range(3):                                # one roundel crest per hanging panel
        cx = W * (k + 0.5) / 3
        d.ellipse([cx - 22, 50 - 22, cx + 22, 50 + 22], outline=(222, 216, 198), width=5)
        d.line([(cx - 13, 50), (cx + 13, 50)], fill=(222, 216, 198), width=5)
    d.rectangle([0, 0, W, 9], fill=(206, 198, 176))   # rod sleeve
    a = cloth(img, 71)
    a *= (0.86 + 0.14 * np.linspace(1, 0, H)[:, None, None] ** 0.5)  # sun-faded towards the hem
    save_rgb(a, "noren.jpg")


def hinomaru():
    W, H = 256, 170
    img = Image.new("RGB", (W, H), (232, 228, 214))
    d = ImageDraw.Draw(img)
    r = H * 0.3
    d.ellipse([W / 2 - r, H / 2 - r, W / 2 + r, H / 2 + r], fill=(176, 30, 34))
    d.rectangle([0, 0, 8, H], fill=(196, 190, 172))
    save_rgb(cloth(img, 81, 0.08), "hinomaru.jpg")


def chart():
    W, H = 512, 384
    paper = 0.86 + 0.07 * (tile_noise(W, H, 91, 64) - 0.5)
    img = Image.fromarray((np.stack([paper, paper * 0.97, paper * 0.86], -1) * 255).astype(np.uint8))
    d = ImageDraw.Draw(img)
    for x in range(32, W, 48):
        d.line([(x, 8), (x, H - 8)], fill=(150, 160, 170), width=1)
    for y in range(24, H, 48):
        d.line([(8, y), (W - 8, y)], fill=(150, 160, 170), width=1)
    rng = np.random.default_rng(92)
    reef = []                                         # barrier reef ring
    for k in range(48):
        a = 2 * math.pi * k / 48
        rr = 150 + 22 * math.sin(a * 3 + 1.0) + 12 * math.sin(a * 7)
        reef.append((W / 2 + rr * 1.25 * math.cos(a), H / 2 + rr * 0.92 * math.sin(a)))
    d.line(reef + reef[:1], fill=(70, 110, 130), width=2)
    for (cx, cy, r, seed) in ((250, 190, 30, 1), (196, 170, 22, 2), (300, 150, 20, 3), (232, 240, 16, 4),
                              (170, 220, 26, 5), (330, 214, 13, 6), (282, 232, 9, 7)):
        g = np.random.default_rng(seed)
        ph = g.uniform(0, 6.28, 3)
        pts = []
        for k in range(28):
            a = 2 * math.pi * k / 28
            rr = r * (1 + 0.22 * math.sin(a * 2 + ph[0]) + 0.14 * math.sin(a * 5 + ph[1]) + 0.07 * math.sin(a * 9 + ph[2]))
            pts.append((cx + rr * 1.2 * math.cos(a), cy + rr * math.sin(a)))
        d.polygon(pts, fill=(196, 186, 150), outline=(60, 70, 66))
    for _ in range(70):                               # soundings
        x, y = rng.uniform(40, W - 40), rng.uniform(30, H - 30)
        d.line([(x - 2, y), (x + 2, y)], fill=(90, 100, 110), width=1)
        d.line([(x, y - 2), (x, y + 2)], fill=(90, 100, 110), width=1)
    d.line([(96, 330), (236, 236), (262, 200)], fill=(170, 40, 36), width=3)   # red grease-pencil plot
    d.ellipse([254, 182, 278, 206], outline=(170, 40, 36), width=3)
    d.line([(420, 60), (312, 148)], fill=(40, 60, 130), width=3)
    d.rectangle([4, 4, W - 5, H - 5], outline=(60, 60, 60), width=2)
    font = ImageFont.truetype(FONT, 22, index=0)
    d.text((W - 16, 14), "トラック諸島", font=font, fill=(50, 50, 50), anchor="rt")
    img = img.filter(ImageFilter.GaussianBlur(0.4))
    img.save(OUT / "chart_truk.jpg", quality=92)
    print("  chart_truk.jpg")


def sake_komo():
    W, H = 256, 128
    y, x = np.mgrid[0:H, 0:W]
    straw = 0.62 + 0.08 * np.sin(y * 2.4) + 0.06 * (tile_noise(W, H, 101, 16) - 0.5)
    arr = np.stack([straw * 1.02, straw * 0.92, straw * 0.62], -1)
    img = Image.fromarray((np.clip(arr, 0, 1) * 255).astype(np.uint8))
    d = ImageDraw.Draw(img)
    font = ImageFont.truetype(FONT, 62, index=0)
    for cx in (64, 192):                              # brand panel repeated front and back
        d.rectangle([cx - 44, 22, cx + 44, 106], fill=(226, 220, 200), outline=(150, 34, 30), width=4)
        d.text((cx, 64), "酒", font=font, fill=(28, 26, 26), anchor="mm")
    for yy in (8, 114):                               # twisted rope bands
        for xx in range(0, W, 8):
            d.line([(xx, yy + 6), (xx + 8, yy)], fill=(120, 100, 60), width=3)
    img.save(OUT / "sake_komo.jpg", quality=92)
    print("  sake_komo.jpg")


def burlap():
    S = 256
    y, x = np.mgrid[0:S, 0:S]
    rng = np.random.default_rng(71)
    warp = 0.5 + 0.5 * np.sin(x * (2 * math.pi * 64 / S))
    weft = 0.5 + 0.5 * np.sin(y * (2 * math.pi * 64 / S))
    weave = np.where(((x // 2) + (y // 2)) % 2 == 0, warp, weft)
    slub = np.repeat(rng.random((S, 1)), S, 1) * 0.5 + np.repeat(rng.random((1, S)), S, 0) * 0.5
    tone = 0.60 + 0.10 * (weave - 0.5) + 0.07 * (slub - 0.5) + 0.16 * (tile_noise(S, S, 72, 64) - 0.5)
    tone += 0.08 * (tile_noise(S, S, 73, 16) - 0.5)
    damp = np.clip((tile_noise(S, S, 74, 128) - 0.55) * 3, 0, 1)[..., None]
    dry = np.array([0.99, 0.90, 0.70])
    wet = np.array([0.80, 0.74, 0.60])
    save_rgb((dry * (1 - damp) + wet * damp) * tone[..., None], "burlap.jpg")


def palm_log():
    S = 256
    y, x = np.mgrid[0:S, 0:S]
    rng = np.random.default_rng(81)
    fibre = np.asarray(Image.fromarray((rng.random((S // 4, S)) * 255).astype(np.uint8)).resize((S, S), Image.BILINEAR)) / 255.0
    fibre_x = np.asarray(Image.fromarray((rng.random((S, S // 4)) * 255).astype(np.uint8)).resize((S, S), Image.BILINEAR)) / 255.0
    scar = 0.5 + 0.5 * np.sin((y + 6 * tile_noise(S, S, 82, 64)) * (2 * math.pi * 8 / S))
    scar2 = 0.5 + 0.5 * np.sin((x + 6 * tile_noise(S, S, 83, 64)) * (2 * math.pi * 8 / S))
    tone = 0.52 + 0.10 * (fibre - 0.5) + 0.10 * (fibre_x - 0.5) + 0.18 * (tile_noise(S, S, 84, 48) - 0.5)
    tone -= 0.07 * (scar ** 10 + scar2 ** 10)
    lichen = np.clip((tile_noise(S, S, 85, 96) - 0.58) * 4, 0, 1)[..., None]
    bark = np.array([0.86, 0.74, 0.60])
    pale = np.array([0.88, 0.86, 0.76])
    save_rgb((bark * (1 - lichen) + pale * lichen) * tone[..., None], "palm_log.jpg")


def wreck_paint():
    """Blistered enamel with a thin rim of exposed primer and sooty oxidized patches."""
    n = 512
    rng = np.random.default_rng(151)
    coarse = tile_noise(n, n, 15, 96)
    oxide = tile_noise(n, n, 16, 24)
    pits = tile_noise(n, n, 17, 4)
    chips = rng.normal(0, 0.035, (n, n))
    wear = coarse * 0.53 + oxide * 0.32 + pits * 0.15 + chips
    panel = np.array([0.31, 0.32, 0.23]) * (0.78 + 0.33 * oxide[..., None])
    for threshold, colour in ((0.53, [0.48, 0.38, 0.25]), (0.555, [0.38, 0.20, 0.105]),
                              (0.64, [0.20, 0.14, 0.10]), (0.71, [0.095, 0.085, 0.08])):
        panel += (colour - panel) * np.clip((wear - threshold) * 38, 0, 1)[..., None]
    soot = np.clip((tile_noise(n, n, 18, 55) - 0.46) * 1.25, 0, 0.6)
    save_rgb(panel * (1 - soot[..., None]) + chips[..., None], "wreck_paint.jpg", quality=94)


def stoneware():
    """Cylindrical wraps. Exposed clay foot, runny iron glaze and brushed slip bands."""
    w, h = 512, 256
    u = np.arange(w)[None, :] / w
    v = 1 - (np.arange(h)[:, None] + 0.5) / h
    for name, seed, base in (("brown", 71, [0.45, 0.245, 0.12]), ("black", 91, [0.21, 0.225, 0.20])):
        rng = np.random.default_rng(seed)
        bloom = tile_noise(w, h, seed, 32)
        fleck = tile_noise(w, h, seed + 1, 4)
        streak = tile_noise(w, h, seed + 2, 6)[0:1]
        run = tile_noise(w, h, seed + 3, 12)[0:1]
        height = v + 0.0025 * np.sin(math.tau * u * 3) + 0.003 * (fleck - 0.5)
        tone = 0.74 + 0.28 * bloom + 0.17 * fleck + 0.04 * np.sin(350 * height)
        glaze = tone[..., None] * base
        glaze += ((streak - 0.5) * 0.14 * v)[..., None] * [1, 0.78, 0.5]
        foot = np.clip((0.19 - 0.09 * run**4 - height) * 180, 0, 1)
        glaze += foot[..., None] * (tone[..., None] * [0.58, 0.39, 0.255] - glaze)
        for z, width in ((0.665, 0.005), (0.705, 0.016), (0.745, 0.005), (0.975, 0.009)):
            band = np.clip((width - abs(height - z)) * 240 + 0.45, 0, 1) * (0.4 + 0.5 * fleck)
            glaze += band[..., None] * ([0.86, 0.68, 0.43] - glaze)
        glaze += (rng.normal(0, 0.025, (h, w)) - 0.15 * (rng.random((h, w)) < 0.016))[..., None]
        save_rgb(glaze, f"glaze_{name}.jpg", quality=95)


def terrain_swatches():
    src = OUT.parents[2] / "src" / "textures" / "dublonisland"
    for name, out in (("laterite_mud", "earth.jpg"), ("coral_sand", "sand.jpg"), ("tropical_jungle", "turf.jpg")):
        Image.open(src / f"{name}_albedo.png").convert("RGB").resize((256, 256), Image.LANCZOS).save(OUT / out, quality=90)
        print(f"  {out} (from terrain {name}_albedo.png)")


def main():
    terrain_swatches()
    burlap()
    palm_log()
    thatch()
    woven_mat()
    tatami()
    signs()
    noren()
    hinomaru()
    chart()
    sake_komo()
    stoneware()
    wreck_paint()


if __name__ == "__main__":
    main()
