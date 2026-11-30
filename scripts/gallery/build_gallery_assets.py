#!/usr/bin/env python3
"""Build web-optimized gallery images, gallery.json manifest, and optional review sheet.

Called by `scripts/gallery/capture_gallery.sh`, or standalone:
  python3 scripts/gallery/build_gallery_assets.py \
      --viewpoints scripts/gallery/viewpoints.tsv \
      --etgold-dir target/gallery/raw/etgold \
      --etlegacy-dir target/gallery/raw/etlegacy \
      --out-dir target/gallery/web \
      --asset-prefix assets/gallery \
      --preset ultra \
      --review-sheet target/gallery/review_sheet.png
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path

try:
    from PIL import Image, ImageDraw, ImageFont
except ImportError as exc:
    sys.exit(f"ERROR: Pillow (PIL) is required to build WebP gallery assets: {exc}")


def parse_vec3(raw: str) -> list[float]:
    parts = [float(p.strip()) for p in raw.split(",")]
    if len(parts) != 3:
        raise ValueError(f"expected 3 comma-separated floats, got {raw!r}")
    return [round(v, 1) for v in parts]


def find_image(directory: Path, stem: str) -> Path | None:
    if not directory.is_dir():
        return None
    for ext in (".png", ".jpg", ".jpeg", ".webp", ".tga"):
        candidate = directory / f"{stem}{ext}"
        if candidate.is_file() and candidate.stat().st_size > 0:
            return candidate
    return None


def load_viewpoints(path: Path, only: set[str] | None) -> list[dict[str, object]]:
    rows: list[dict[str, object]] = []
    for lineno, raw_line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        cols = raw_line.split("\t")
        if len(cols) < 9:
            raise ValueError(
                f"{path}:{lineno}: expected 9 tab-separated columns "
                f"(id, map, title, caption, source, cam_pos, cam_look, pitch, yaw), got {len(cols)}"
            )
        shot_id, map_name, title, caption, source, cam_pos, cam_look, pitch, yaw = [
            c.strip() for c in cols[:9]
        ]
        if only is not None and shot_id not in only:
            continue
        rows.append(
            {
                "id": shot_id,
                "map": map_name,
                "title": title,
                "caption": caption,
                "source": source,
                "cam_pos": parse_vec3(cam_pos),
                "cam_look": cam_look,
                "pitch": round(float(pitch), 1),
                "yaw": round(float(yaw), 1),
            }
        )
    return rows


def resize_cover(img: Image.Image, target_w: int, target_h: int) -> Image.Image:
    if img.size == (target_w, target_h):
        return img
    return img.resize((target_w, target_h), Image.Resampling.LANCZOS)


def save_webp(img: Image.Image, dest: Path, quality: int) -> int:
    dest.parent.mkdir(parents=True, exist_ok=True)
    img.save(dest, format="WEBP", quality=quality, method=6)
    return dest.stat().st_size


def build_review_sheet(
    pairs: list[tuple[str, str, Image.Image, Image.Image | None]],
    out_path: Path,
    preset_label: str,
    thumb_w: int = 640,
) -> None:
    if not pairs:
        return
    pad = 12
    header_h = 28
    sample = pairs[0][2]
    thumb_h = max(1, round(thumb_w * sample.height / sample.width))
    cols = 2 if any(etl is not None for _, _, _, etl in pairs) else 1
    sheet_w = cols * thumb_w + (cols + 1) * pad
    row_h = header_h + thumb_h + pad
    sheet_h = len(pairs) * row_h + pad

    sheet = Image.new("RGB", (sheet_w, sheet_h), (19, 23, 18))
    draw = ImageDraw.Draw(sheet)
    font = ImageFont.load_default()

    for idx, (shot_id, title, etg, etl) in enumerate(pairs):
        y = pad + idx * row_h
        x0 = pad
        draw.rectangle([x0, y, x0 + thumb_w, y + header_h], fill=(28, 34, 26))
        draw.text(
            (x0 + 8, y + 8),
            f"{title} ({shot_id}) - ETGold {preset_label}",
            fill=(235, 220, 175),
            font=font,
        )
        sheet.paste(resize_cover(etg, thumb_w, thumb_h), (x0, y + header_h))

        if cols == 2:
            x1 = pad * 2 + thumb_w
            draw.rectangle([x1, y, x1 + thumb_w, y + header_h], fill=(28, 34, 26))
            draw.text(
                (x1 + 8, y + 8),
                f"{title} ({shot_id}) - ET:Legacy",
                fill=(185, 195, 180),
                font=font,
            )
            if etl is not None:
                sheet.paste(resize_cover(etl, thumb_w, thumb_h), (x1, y + header_h))

    out_path.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(out_path, format="PNG")


def refresh_tsv_viewpoints(tsv_path: Path, extracted_path: Path) -> None:
    """Update `spectator` rows in viewpoints.tsv from `ab_diff viewpoints --neutral-spectator`."""
    extracted: dict[str, tuple[str, str, str, str]] = {}
    for line in extracted_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        cols = line.split("\t")
        if len(cols) >= 6:
            _label, map_name, pos, look, pitch, yaw = cols[:6]
            extracted.setdefault(map_name, (pos, look, pitch, yaw))

    updated_lines: list[str] = []
    for raw_line in tsv_path.read_text(encoding="utf-8").splitlines():
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            updated_lines.append(raw_line)
            continue
        cols = raw_line.split("\t")
        if len(cols) >= 9 and cols[4].strip() == "spectator":
            map_name = cols[1].strip()
            if map_name in extracted:
                pos, look, pitch, yaw = extracted[map_name]
                cols[5], cols[6], cols[7], cols[8] = pos, look, pitch, yaw
                raw_line = "\t".join(cols)
        updated_lines.append(raw_line)

    tsv_path.write_text("\n".join(updated_lines) + "\n", encoding="utf-8")


def forward_vec(pitch_deg: float, yaw_deg: float) -> tuple[float, float, float]:
    """Quake/ET angles (pitch down-positive, yaw) -> unit forward vector in ET Z-up."""
    p = math.radians(pitch_deg)
    y = math.radians(yaw_deg)
    return (math.cos(p) * math.cos(y), math.cos(p) * math.sin(y), -math.sin(p))


def resolve_cam_look(pos: list[float], cam_look: str, pitch: float, yaw: float) -> str:
    if cam_look and cam_look != "-":
        return cam_look
    fx, fy, fz = forward_vec(pitch, yaw)
    return f"{pos[0] + fx * 256.0:.1f},{pos[1] + fy * 256.0:.1f},{pos[2] + fz * 256.0:.1f}"


def emit_resolved_tsv(rows: list[dict[str, object]]) -> None:
    for row in rows:
        pos = row["cam_pos"]
        assert isinstance(pos, list)
        pos_s = f"{pos[0]:.1f},{pos[1]:.1f},{pos[2]:.1f}"
        pitch = float(row["pitch"])
        yaw = float(row["yaw"])
        look_s = resolve_cam_look(pos, str(row["cam_look"]), pitch, yaw)
        print(f"{row['id']}\t{row['map']}\t{pos_s}\t{look_s}\t{pitch:.1f}\t{yaw:.1f}")


def format_preset_label(preset: str) -> str:
    key = preset.strip().lower()
    if key in ("etgold", "et_gold", "et-gold", "et gold"):
        return "ET Gold"
    return preset.capitalize()


def main() -> int:
    parser = argparse.ArgumentParser(description="Optimize ETGold gallery captures for the web.")
    parser.add_argument("--viewpoints", type=Path, required=True)
    parser.add_argument("--refresh-from", type=Path, default=None)
    parser.add_argument("--emit-resolved", action="store_true")
    parser.add_argument("--etgold-dir", type=Path, default=None)
    parser.add_argument("--etlegacy-dir", type=Path, default=None)
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--asset-prefix", default="assets/gallery")
    parser.add_argument("--preset", default="etgold")
    parser.add_argument("--full-width", type=int, default=1920)
    parser.add_argument("--full-height", type=int, default=1080)
    parser.add_argument("--thumb-width", type=int, default=640)
    parser.add_argument("--quality", type=int, default=86)
    parser.add_argument("--thumb-quality", type=int, default=82)
    parser.add_argument("--only", default="")
    parser.add_argument("--review-sheet", type=Path, default=None)
    args = parser.parse_args()

    if args.refresh_from is not None:
        refresh_tsv_viewpoints(args.viewpoints, args.refresh_from)
        return 0

    only = {s.strip() for s in args.only.split(",") if s.strip()} or None
    rows = load_viewpoints(args.viewpoints, only)
    if not rows:
        sys.exit("ERROR: no viewpoints selected")

    if args.emit_resolved:
        emit_resolved_tsv(rows)
        return 0

    if args.etgold_dir is None or args.out_dir is None:
        parser.error("--etgold-dir and --out-dir are required unless --refresh-from is set")

    args.out_dir.mkdir(parents=True, exist_ok=True)
    prefix = args.asset_prefix.rstrip("/")
    thumb_h = max(1, round(args.thumb_width * args.full_height / args.full_width))

    items: list[dict[str, object]] = []
    review_pairs: list[tuple[str, str, Image.Image, Image.Image | None]] = []
    missing: list[str] = []

    for row in rows:
        shot_id = str(row["id"])
        etg_path = find_image(args.etgold_dir, shot_id)
        if etg_path is None:
            missing.append(f"etgold:{shot_id}")
            continue

        etg_img = Image.open(etg_path).convert("RGB")
        etg_full = resize_cover(etg_img, args.full_width, args.full_height)
        etg_thumb = resize_cover(etg_full, args.thumb_width, thumb_h)

        etg_name = f"{shot_id}-etgold.webp"
        etg_thumb_name = f"{shot_id}-etgold-thumb.webp"
        etg_bytes = save_webp(etg_full, args.out_dir / etg_name, args.quality)
        save_webp(etg_thumb, args.out_dir / etg_thumb_name, args.thumb_quality)

        etl_full: Image.Image | None = None
        etl_name: str | None = None
        etl_thumb_name: str | None = None
        etl_bytes = 0

        if args.etlegacy_dir is not None:
            etl_path = find_image(args.etlegacy_dir, shot_id)
            if etl_path is not None:
                etl_img = Image.open(etl_path).convert("RGB")
                etl_full = resize_cover(etl_img, args.full_width, args.full_height)
                etl_thumb = resize_cover(etl_full, args.thumb_width, thumb_h)
                etl_name = f"{shot_id}-etlegacy.webp"
                etl_thumb_name = f"{shot_id}-etlegacy-thumb.webp"
                etl_bytes = save_webp(etl_full, args.out_dir / etl_name, args.quality)
                save_webp(etl_thumb, args.out_dir / etl_thumb_name, args.thumb_quality)

        item: dict[str, object] = {
            "id": shot_id,
            "map": row["map"],
            "title": row["title"],
            "caption": row["caption"],
            "source": row["source"],
            "etgold": f"{prefix}/{etg_name}",
            "etgoldThumb": f"{prefix}/{etg_thumb_name}",
            "width": args.full_width,
            "height": args.full_height,
            "camera": {
                "pos": row["cam_pos"],
                "pitch": row["pitch"],
                "yaw": row["yaw"],
            },
        }
        if etl_name is not None and etl_thumb_name is not None:
            item["etlegacy"] = f"{prefix}/{etl_name}"
            item["etlegacyThumb"] = f"{prefix}/{etl_thumb_name}"

        items.append(item)
        review_pairs.append((shot_id, str(row["title"]), etg_full, etl_full))
        etl_info = f", etlegacy={etl_bytes / 1024:.0f} KB" if etl_bytes else ""
        print(f"  [ok] {shot_id}: etgold={etg_bytes / 1024:.0f} KB{etl_info}")

    if not items:
        sys.exit(f"ERROR: no screenshots converted (missing: {', '.join(missing)})")

    preset_label = format_preset_label(args.preset)
    manifest = {
        "preset": args.preset,
        "presetLabel": preset_label,
        "width": args.full_width,
        "height": args.full_height,
        "items": items,
    }
    manifest_path = args.out_dir / "gallery.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {manifest_path} ({len(items)} item(s))")

    if args.review_sheet is not None:
        build_review_sheet(review_pairs, args.review_sheet, preset_label)
        print(f"Wrote review sheet: {args.review_sheet}")

    if missing:
        print(f"WARN: missing raw captures: {', '.join(missing)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
