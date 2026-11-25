#!/usr/bin/env python3
"""Generate ETGold brand identity assets: SVG, hicolor PNGs, Windows .ico,
macOS .icns, embedded runtime UI/window icons, and styled macOS DMG background.

Run from the repository root:
    python3 scripts/generate_brand_assets.py
"""

from __future__ import annotations

import io
import math
import struct
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

ROOT = Path(__file__).resolve().parent.parent
DIST_ICONS = ROOT / "dist" / "icons"
CLIENT_ICONS = ROOT / "crates" / "etgold-client" / "assets" / "icons"
DMG_BG_PATH = ROOT / "dist" / "macos" / "dmg-background.png"
FONT_BOLD = ROOT / "crates" / "etgold-client" / "assets" / "fonts" / "NotoSans-Bold.ttf"

# ETGold tactical palette (matches crates/etgold-client/src/ui/theme.rs)
BG_DARK = (0x13, 0x17, 0x12)
BG_PANEL = (0x1B, 0x22, 0x19)
BG_ELEVATED = (0x25, 0x2E, 0x22)
BORDER_GUNMETAL = (0x3A, 0x45, 0x36)
GOLD_LIGHT = (0xF2, 0xD2, 0x7A)
GOLD_MID = (0xD8, 0xAE, 0x48)
GOLD_DARK = (0x8F, 0x6B, 0x1E)
CRIMSON = (0xB8, 0x22, 0x1E)
CRIMSON_BRIGHT = (0xD9, 0x35, 0x2E)
PARCHMENT = (0xE3, 0xDF, 0xD3)
MUTED = (0x9A, 0xA3, 0x95)


def octagon_points(cx: float, cy: float, r: float, cut: float) -> list[tuple[float, float]]:
    """Return vertices of a chamfered tactical octagon centered at (cx, cy)."""
    left, right = cx - r, cx + r
    top, bottom = cy - r, cy + r
    return [
        (left + cut, top),
        (right - cut, top),
        (right, top + cut),
        (right, bottom - cut),
        (right - cut, bottom),
        (left + cut, bottom),
        (left, bottom - cut),
        (left, top + cut),
    ]


def render_master_icon(size: int = 1024) -> Image.Image:
    """Render a crisp, high-resolution ETGold tactical badge icon."""
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    cx = cy = size / 2.0
    pad = size * 0.055
    r_outer = size / 2.0 - pad
    cut_outer = r_outer * 0.28

    # Soft outer drop shadow
    shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    sdraw = ImageDraw.Draw(shadow)
    sdraw.polygon(
        octagon_points(cx, cy + size * 0.016, r_outer, cut_outer),
        fill=(0, 0, 0, 140),
    )
    shadow = shadow.filter(ImageFilter.GaussianBlur(radius=size * 0.022))
    img = Image.alpha_composite(img, shadow)
    draw = ImageDraw.Draw(img)

    # Metallic gold outer chamfer rim with vertical gradient
    rim_mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(rim_mask).polygon(octagon_points(cx, cy, r_outer, cut_outer), fill=255)
    rim_grad = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    rdraw = ImageDraw.Draw(rim_grad)
    y0, y1 = int(cy - r_outer), int(cy + r_outer)
    span = max(1, y1 - y0)
    for y in range(y0, y1 + 1):
        t = (y - y0) / span
        if t < 0.45:
            u = t / 0.45
            col = tuple(int(GOLD_LIGHT[i] * (1 - u) + GOLD_MID[i] * u) for i in range(3))
        else:
            u = (t - 0.45) / 0.55
            col = tuple(int(GOLD_MID[i] * (1 - u) + GOLD_DARK[i] * u) for i in range(3))
        rdraw.line([(0, y), (size, y)], fill=(*col, 255))
    img.paste(rim_grad, (0, 0), rim_mask)
    draw = ImageDraw.Draw(img)

    # Inner gunmetal bevel & olive-charcoal tactical plate
    r_bevel = r_outer * 0.915
    draw.polygon(
        octagon_points(cx, cy, r_bevel, r_bevel * 0.27),
        fill=(*BORDER_GUNMETAL, 255),
    )
    r_plate = r_outer * 0.875
    plate_mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(plate_mask).polygon(
        octagon_points(cx, cy, r_plate, r_plate * 0.26), fill=255
    )
    plate_grad = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    pdraw = ImageDraw.Draw(plate_grad)
    py0, py1 = int(cy - r_plate), int(cy + r_plate)
    pspan = max(1, py1 - py0)
    for y in range(py0, py1 + 1):
        t = (y - py0) / pspan
        col = tuple(int(BG_ELEVATED[i] * (1 - t) + BG_DARK[i] * t) for i in range(3))
        pdraw.line([(0, y), (size, y)], fill=(*col, 255))
    img.paste(plate_grad, (0, 0), plate_mask)
    draw = ImageDraw.Draw(img)

    # Subtle tactical crosshair ring & ticks behind monogram
    ring_r = r_plate * 0.78
    ring_w = max(2, int(size * 0.010))
    draw.ellipse(
        [cx - ring_r, cy - ring_r, cx + ring_r, cy + ring_r],
        outline=(*GOLD_DARK, 110),
        width=ring_w,
    )
    tick_in = ring_r * 0.86
    tick_out = ring_r * 1.08
    for angle_deg in (0, 90, 180, 270):
        rad = math.radians(angle_deg)
        draw.line(
            [
                (cx + math.cos(rad) * tick_in, cy + math.sin(rad) * tick_in),
                (cx + math.cos(rad) * tick_out, cy + math.sin(rad) * tick_out),
            ],
            fill=(*GOLD_MID, 145),
            width=max(2, int(size * 0.012)),
        )

    # Crimson tactical bar below monogram
    bar_w = r_plate * 1.06
    bar_h = size * 0.058
    bar_y = cy + r_plate * 0.36
    draw.rounded_rectangle(
        [cx - bar_w / 2.0, bar_y, cx + bar_w / 2.0, bar_y + bar_h],
        radius=size * 0.012,
        fill=(*CRIMSON, 255),
        outline=(*GOLD_DARK, 220),
        width=max(1, int(size * 0.008)),
    )
    # Subtle highlight strip on top of crimson bar
    draw.rectangle(
        [
            cx - bar_w / 2.0 + size * 0.014,
            bar_y + size * 0.009,
            cx + bar_w / 2.0 - size * 0.014,
            bar_y + size * 0.020,
        ],
        fill=(*CRIMSON_BRIGHT, 180),
    )

    # Bold "ET" monogram in metallic gold (balanced vertically above the crimson bar)
    font_size = int(size * 0.43)
    font = ImageFont.truetype(str(FONT_BOLD), font_size)
    text = "ET"
    bbox = draw.textbbox((0, 0), text, font=font)
    tw = bbox[2] - bbox[0]
    th = bbox[3] - bbox[1]
    tx = cx - tw / 2.0 - bbox[0]
    ty = cy - th / 2.0 - bbox[1] - size * 0.055

    # Text shadow
    draw.text((tx, ty + size * 0.018), text, font=font, fill=(0, 0, 0, 200))

    # Gradient-filled text composited cleanly via alpha_composite
    text_mask = Image.new("L", (size, size), 0)
    ImageDraw.Draw(text_mask).text((tx, ty), text, font=font, fill=255)
    text_grad = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    tdraw = ImageDraw.Draw(text_grad)
    ty0, ty1 = int(cy - th / 2.0 - size * 0.09), int(cy + th / 2.0 + size * 0.02)
    tspan = max(1, ty1 - ty0)
    for y in range(max(0, ty0), min(size, ty1 + 1)):
        t = (y - ty0) / tspan
        if t < 0.42:
            u = t / 0.42
            col = tuple(int(GOLD_LIGHT[i] * (1 - u) + GOLD_MID[i] * u) for i in range(3))
        else:
            u = (t - 0.42) / 0.58
            col = tuple(int(GOLD_MID[i] * (1 - u) + GOLD_DARK[i] * u) for i in range(3))
        tdraw.line([(0, y), (size, y)], fill=(*col, 255))
    text_grad.putalpha(text_mask)
    img = Image.alpha_composite(img, text_grad)
    draw = ImageDraw.Draw(img)

    # Small corner rivets on plate
    rivet_r = size * 0.016
    rivet_d = r_plate * 0.72
    for sx in (-1, 1):
        for sy in (-1, 1):
            rx = cx + sx * rivet_d
            ry = cy + sy * rivet_d
            draw.ellipse(
                [rx - rivet_r, ry - rivet_r, rx + rivet_r, ry + rivet_r],
                fill=(*GOLD_DARK, 210),
                outline=(*GOLD_LIGHT, 160),
                width=max(1, int(size * 0.004)),
            )

    return img


def write_svg(path: Path) -> None:
    """Write a clean standalone vector SVG matching the raster emblem."""
    svg = """<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
  <defs>
    <linearGradient id="goldRim" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#f2d27a"/>
      <stop offset="45%" stop-color="#d8ae48"/>
      <stop offset="100%" stop-color="#8f6b1e"/>
    </linearGradient>
    <linearGradient id="plateGrad" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#252e22"/>
      <stop offset="100%" stop-color="#131712"/>
    </linearGradient>
    <linearGradient id="textGold" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#f5dc8e"/>
      <stop offset="48%" stop-color="#d8ae48"/>
      <stop offset="100%" stop-color="#9b7422"/>
    </linearGradient>
  </defs>
  <!-- Chamfered gold outer badge -->
  <polygon points="156,28 356,28 484,156 484,356 356,484 156,484 28,356 28,156"
           fill="url(#goldRim)"/>
  <!-- Gunmetal bevel -->
  <polygon points="164,47 348,47 465,164 465,348 348,465 164,465 47,348 47,164"
           fill="#3a4536"/>
  <!-- Tactical olive-charcoal plate -->
  <polygon points="169,57 343,57 455,169 455,343 343,455 169,455 57,343 57,169"
           fill="url(#plateGrad)"/>
  <!-- Crosshair reticle ring -->
  <circle cx="256" cy="256" r="156" fill="none" stroke="#8f6b1e" stroke-opacity="0.45" stroke-width="5"/>
  <g stroke="#d8ae48" stroke-opacity="0.58" stroke-width="6" stroke-linecap="round">
    <line x1="256" y1="86" x2="256" y2="120"/>
    <line x1="256" y1="392" x2="256" y2="426"/>
    <line x1="86" y1="256" x2="120" y2="256"/>
    <line x1="392" y1="256" x2="426" y2="256"/>
  </g>
  <!-- Bold ET monogram -->
  <text x="256" y="298" text-anchor="middle"
        font-family="Noto Sans, DejaVu Sans, Liberation Sans, Arial, sans-serif"
        font-weight="800" font-size="214" letter-spacing="-4"
        fill="#000000" fill-opacity="0.72" dy="9">ET</text>
  <text x="256" y="298" text-anchor="middle"
        font-family="Noto Sans, DejaVu Sans, Liberation Sans, Arial, sans-serif"
        font-weight="800" font-size="214" letter-spacing="-4"
        fill="url(#textGold)" stroke="#f2d27a" stroke-opacity="0.5" stroke-width="2">ET</text>
  <!-- Crimson tactical bar -->
  <rect x="150" y="330" width="212" height="29" rx="6"
        fill="#b8221e" stroke="#8f6b1e" stroke-width="4"/>
  <rect x="158" y="335" width="196" height="5" rx="2" fill="#d9352e" fill-opacity="0.75"/>
  <!-- Corner rivets -->
  <g fill="#8f6b1e" stroke="#f2d27a" stroke-width="2">
    <circle cx="112" cy="112" r="8"/>
    <circle cx="400" cy="112" r="8"/>
    <circle cx="112" cy="400" r="8"/>
    <circle cx="400" cy="400" r="8"/>
  </g>
</svg>
"""
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(svg, encoding="utf-8")


def write_icns(master: Image.Image, path: Path) -> None:
    """Write a valid Apple .icns container using PNG-encoded icon chunks."""
    # Standard macOS ICNS PNG-bearing chunk types: (fourcc, pixel_size)
    chunks_spec = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"icp6", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024),
    ]
    payload = bytearray()
    for fourcc, sz in chunks_spec:
        resized = master.resize((sz, sz), Image.Resampling.LANCZOS) if sz != master.width else master
        buf = io.BytesIO()
        resized.save(buf, format="PNG", optimize=True)
        png_bytes = buf.getvalue()
        payload.extend(fourcc)
        payload.extend(struct.pack(">I", 8 + len(png_bytes)))
        payload.extend(png_bytes)

    total_len = 8 + len(payload)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("wb") as f:
        f.write(b"icns")
        f.write(struct.pack(">I", total_len))
        f.write(payload)


def write_dmg_background(master: Image.Image, path: Path) -> None:
    """Render a 660x400 tactical dark olive-charcoal macOS DMG background."""
    w, h = 660, 400
    img = Image.new("RGBA", (w, h), (*BG_DARK, 255))
    draw = ImageDraw.Draw(img)

    # Subtle vertical bunker gradient
    for y in range(h):
        t = y / max(1, h - 1)
        col = tuple(int(BG_ELEVATED[i] * (1 - t) + BG_DARK[i] * t) for i in range(3))
        draw.line([(0, y), (w, y)], fill=(*col, 255))

    # Crisp tactical frame border
    draw.rectangle([12, 12, w - 13, h - 13], outline=(*BORDER_GUNMETAL, 255), width=2)
    draw.rectangle([16, 16, w - 17, h - 17], outline=(*GOLD_DARK, 110), width=1)

    # Top olive title header strip
    draw.rectangle([17, 17, w - 18, 86], fill=(0x19, 0x20, 0x17, 255))
    draw.line([(17, 86), (w - 18, 86)], fill=(*GOLD_MID, 180), width=2)

    # Small emblem in top header
    mini = master.resize((48, 48), Image.Resampling.LANCZOS)
    img.alpha_composite(mini, (36, 28))

    title_font = ImageFont.truetype(str(FONT_BOLD), 26)
    sub_font = ImageFont.truetype(str(FONT_BOLD), 13)
    hint_font = ImageFont.truetype(str(FONT_BOLD), 14)

    draw.text((96, 30), "ETGOLD", font=title_font, fill=(*GOLD_LIGHT, 255))
    draw.text(
        (96, 60),
        "WOLFENSTEIN: ENEMY TERRITORY CLIENT",
        font=sub_font,
        fill=(*MUTED, 255),
    )

    # Center drop-zone slots for ETGold.app (x=185, y=225) -> Applications (x=475, y=225)
    for cx in (185, 475):
        draw.rounded_rectangle(
            [cx - 72, 148, cx + 72, 292],
            radius=12,
            fill=(0x13, 0x17, 0x12, 175),
            outline=(*BORDER_GUNMETAL, 220),
            width=2,
        )

    # Gold directional drag arrow between the two slots
    arrow_y = 220
    draw.line([(282, arrow_y), (366, arrow_y)], fill=(*GOLD_MID, 235), width=6)
    draw.polygon(
        [(362, arrow_y - 16), (392, arrow_y), (362, arrow_y + 16)],
        fill=(*GOLD_LIGHT, 255),
    )

    # Bottom instruction strip
    hint = "Drag ETGold into Applications to install"
    bbox = draw.textbbox((0, 0), hint, font=hint_font)
    hw = bbox[2] - bbox[0]
    draw.text(((w - hw) / 2.0, 340), hint, font=hint_font, fill=(*PARCHMENT, 225))

    path.parent.mkdir(parents=True, exist_ok=True)
    img.convert("RGB").save(path, format="PNG", optimize=True)


def main() -> None:
    master = render_master_icon(1024)

    # 1. Master SVG
    write_svg(DIST_ICONS / "etgold.svg")

    # 2. Linux hicolor PNGs
    for sz in (16, 32, 48, 64, 128, 256, 512):
        out = DIST_ICONS / "hicolor" / f"{sz}x{sz}" / "apps" / "etgold.png"
        out.parent.mkdir(parents=True, exist_ok=True)
        master.resize((sz, sz), Image.Resampling.LANCZOS).save(out, format="PNG", optimize=True)

    # 3. Embedded client assets (runtime window icon + high-DPI onboarding emblem)
    CLIENT_ICONS.mkdir(parents=True, exist_ok=True)
    master.resize((64, 64), Image.Resampling.LANCZOS).save(
        CLIENT_ICONS / "etgold-64.png", format="PNG", optimize=True
    )
    master.resize((256, 256), Image.Resampling.LANCZOS).save(
        CLIENT_ICONS / "etgold-256.png", format="PNG", optimize=True
    )

    # 4. Windows multi-resolution .ico
    ico_sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    master.save(DIST_ICONS / "etgold.ico", format="ICO", sizes=ico_sizes)

    # 5. macOS .icns
    write_icns(master, DIST_ICONS / "ETGold.icns")

    # 6. macOS DMG background
    write_dmg_background(master, DMG_BG_PATH)

    print("Generated ETGold brand assets successfully.")


if __name__ == "__main__":
    main()
