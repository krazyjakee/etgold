#!/usr/bin/env python3
# /// script
# dependencies = ["cairosvg", "pillow"]
# ///
"""Export ETGold branding from the two SVG masters in dist/icons.

Run with 'uv run scripts/generate_brand_assets.py' or install CairoSVG and
Pillow before running with python3. CairoSVG needs the Cairo shared library.
"""

from __future__ import annotations

import io
import shutil
import struct
from pathlib import Path
from textwrap import indent

import cairosvg
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
DIST_ICONS = ROOT / "dist" / "icons"
EMBLEM = DIST_ICONS / "etgold.svg"
WORDMARK = DIST_ICONS / "etgold-wordmark.svg"
WEB_ASSETS = ROOT / "website" / "assets"
DOC_ASSETS = ROOT / "docs" / "assets"
CLIENT_ICONS = ROOT / "crates" / "etgold-client" / "assets" / "icons"
DMG_BG_PATH = ROOT / "dist" / "macos" / "dmg-background.png"
FONT_BOLD = ROOT / "crates" / "etgold-client" / "assets" / "fonts" / "NotoSans-Bold.ttf"
SUBTITLE = "WOLFENSTEIN: ENEMY TERRITORY CLIENT"

# ETGold tactical palette (matches crates/etgold-client/src/ui/theme.rs)
BG_DARK = (0x13, 0x17, 0x12)
BG_ELEVATED = (0x25, 0x2E, 0x22)
BORDER_GUNMETAL = (0x3A, 0x45, 0x36)
GOLD_LIGHT = (0xF2, 0xD2, 0x7A)
GOLD_MID = (0xD8, 0xAE, 0x48)
GOLD_DARK = (0x8F, 0x6B, 0x1E)
PARCHMENT = (0xE3, 0xDF, 0xD3)
MUTED = (0x9A, 0xA3, 0x95)


def render_svg(path: Path, width: int) -> Image.Image:
    png = cairosvg.svg2png(bytestring=path.read_bytes(), output_width=width)
    with Image.open(io.BytesIO(png)) as image:
        return image.convert("RGBA")


def update_menu_preview() -> None:
    """Keep the HTML preview usable offline as a single file."""
    path = ROOT / "docs" / "html" / "menu-preview.html"
    start = "      <!-- BEGIN generated ETGold logo -->\n"
    end = "      <!-- END generated ETGold logo -->"
    before, rest = path.read_text(encoding="utf-8").split(start)
    _, after = rest.split(end)
    artwork = "".join(indent(svg.read_text(encoding="utf-8"), "      ") for svg in (EMBLEM, WORDMARK))
    path.write_text(before + start + artwork + end + after, encoding="utf-8")


def write_banner(master: Image.Image) -> None:
    """Typeset the README header over the unbranded street scene."""
    background = Image.open(DOC_ASSETS / "banner-background.jpg").convert("RGBA")
    mark = render_svg(WORDMARK, 696)
    badge = master.resize((264, 264), Image.Resampling.LANCZOS)
    x = (background.width - badge.width - 44 - mark.width) // 2
    y = background.height // 2 - 42
    background.alpha_composite(badge, (x, y - 126))
    x += badge.width + 44
    background.alpha_composite(mark, (x, y - 116))

    font = ImageFont.truetype(str(FONT_BOLD), 29)
    draw = ImageDraw.Draw(background)
    spacing = (mark.width - sum(font.getlength(c) for c in SUBTITLE)) / (len(SUBTITLE) - 1)
    for char in SUBTITLE:
        draw.text((x, y + 113), char, font=font, fill=PARCHMENT, anchor="ls")
        x += font.getlength(char) + spacing
    background.convert("RGB").save(DOC_ASSETS / "banner.jpg", quality=86, optimize=True)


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
    img.alpha_composite(render_svg(WORDMARK, 96), (96, 33))

    sub_font = ImageFont.truetype(str(FONT_BOLD), 13)
    hint_font = ImageFont.truetype(str(FONT_BOLD), 14)

    draw.text((96, 60), SUBTITLE, font=sub_font, fill=(*MUTED, 255))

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
    master = render_svg(EMBLEM, 1024)

    # The static site is deployed independently of dist/.
    WEB_ASSETS.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(EMBLEM, WEB_ASSETS / "insignia.svg")
    shutil.copyfile(WORDMARK, WEB_ASSETS / WORDMARK.name)

    CLIENT_ICONS.mkdir(parents=True, exist_ok=True)
    render_svg(WORDMARK, 384).save(CLIENT_ICONS / "etgold-wordmark.png", optimize=True)
    for sz in (16, 32, 48, 64, 128, 256, 512):
        out = DIST_ICONS / "hicolor" / f"{sz}x{sz}" / "apps" / "etgold.png"
        out.parent.mkdir(parents=True, exist_ok=True)
        master.resize((sz, sz), Image.Resampling.LANCZOS).save(out, optimize=True)
        if sz in (64, 256):
            shutil.copyfile(out, CLIENT_ICONS / f"etgold-{sz}.png")

    ico_sizes = [(sz, sz) for sz in (16, 24, 32, 48, 64, 128, 256)]
    master.save(DIST_ICONS / "etgold.ico", format="ICO", sizes=ico_sizes)
    write_icns(master, DIST_ICONS / "ETGold.icns")
    write_dmg_background(master, DMG_BG_PATH)
    write_banner(master)
    update_menu_preview()


if __name__ == "__main__":
    main()
