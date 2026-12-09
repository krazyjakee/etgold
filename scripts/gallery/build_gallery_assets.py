#!/usr/bin/env python3
"""Build web-optimized gallery images, gallery.json manifest, luma metrics, and review sheet.

Called by `scripts/gallery/capture_gallery.sh`, or standalone:
  python3 scripts/gallery/build_gallery_assets.py \
      --viewpoints scripts/gallery/viewpoints.tsv \
      --etgold-dir target/gallery/raw/etgold \
      --classic-dir target/gallery/raw/etgold_classic \
      --etlegacy-dir target/gallery/raw/etlegacy \
      --out-dir target/gallery/web \
      --asset-prefix assets/gallery \
      --preset etgold \
      --capture-config target/gallery/capture_config.json \
      --review-sheet target/gallery/review_sheet.png
"""

from __future__ import annotations

import argparse
import json
import math
import shutil
import sys
import textwrap
from pathlib import Path

try:
    from PIL import Image, ImageDraw, ImageFont
except ImportError as exc:
    sys.exit(f"ERROR: Pillow (PIL) is required to build WebP gallery assets: {exc}")


# Thresholds for automated visual regression warnings (Issue #8).
STD_RATIO_MIN_WARN = 0.70
STD_RATIO_MAX_WARN = 1.45
SKY_DELTA_WARN = 18.0
SHADOW_P10_DELTA_WARN = 18.0


def parse_vec3(raw: str) -> list[float]:
    parts = [float(p.strip()) for p in raw.split(",")]
    if len(parts) != 3:
        raise ValueError(f"expected 3 comma-separated floats, got {raw!r}")
    return [round(v, 1) for v in parts]


def find_image(directory: Path | None, stem: str) -> Path | None:
    if directory is None or not directory.is_dir():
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


def histogram_percentile(hist: list[int], total: int, fraction: float) -> float:
    if total <= 0:
        return 0.0
    target = fraction * total
    cumulative = 0
    for level, count in enumerate(hist):
        cumulative += count
        if cumulative >= target:
            return float(level)
    return 255.0


def histogram_stats(hist: list[int]) -> tuple[float, float, float, float, float]:
    """Return (mean, std, p10, p50, p90) from a 256-bin grayscale histogram."""
    total = sum(hist)
    if total <= 0:
        return (0.0, 0.0, 0.0, 0.0, 0.0)
    sum_x = sum(i * c for i, c in enumerate(hist))
    sum_x2 = sum(i * i * c for i, c in enumerate(hist))
    mean = sum_x / total
    var = max(0.0, (sum_x2 / total) - (mean * mean))
    std = math.sqrt(var)
    p10 = histogram_percentile(hist, total, 0.10)
    p50 = histogram_percentile(hist, total, 0.50)
    p90 = histogram_percentile(hist, total, 0.90)
    return (mean, std, p10, p50, p90)


def compute_image_metrics(img: Image.Image) -> dict[str, float]:
    """Compute Rec.601 luma percentiles (10th/50th/90th), std-dev, and sky/shadow stats."""
    gray = img.convert("L")
    hist = gray.histogram()
    total = sum(hist)
    mean, std, p10, p50, p90 = histogram_stats(hist)

    # Bottom-decile shadow mean and dark-pixel fraction (< 32 luma).
    p10_int = int(round(p10))
    shadow_count = sum(hist[: p10_int + 1])
    shadow_mean = (
        sum(i * hist[i] for i in range(p10_int + 1)) / shadow_count if shadow_count > 0 else 0.0
    )
    shadow_frac = sum(hist[:32]) / total if total > 0 else 0.0

    # Upper 30% band approximates sky/horizon brightness for outdoor viewpoints.
    w, h = gray.size
    sky_h = max(1, int(round(h * 0.30)))
    sky_hist = gray.crop((0, 0, w, sky_h)).histogram()
    sky_mean, _sky_std, _sky_p10, _sky_p50, sky_p90 = histogram_stats(sky_hist)

    return {
        "mean": round(mean, 2),
        "std": round(std, 2),
        "p10": round(p10, 1),
        "p50": round(p50, 1),
        "p90": round(p90, 1),
        "shadowMean": round(shadow_mean, 2),
        "shadowFrac": round(shadow_frac, 4),
        "skyMean": round(sky_mean, 2),
        "skyP90": round(sky_p90, 1),
    }


def compute_comparison_deltas(
    target: dict[str, float], ref: dict[str, float]
) -> dict[str, object]:
    """Compare target (ETGold) luma/contrast/sky/shadow metrics against ET:Legacy reference."""
    delta_p10 = round(target["p10"] - ref["p10"], 1)
    delta_p50 = round(target["p50"] - ref["p50"], 1)
    delta_p90 = round(target["p90"] - ref["p90"], 1)
    delta_mean = round(target["mean"] - ref["mean"], 2)
    delta_std = round(target["std"] - ref["std"], 2)
    std_ratio = round(target["std"] / ref["std"], 3) if ref["std"] > 1e-6 else 1.0
    delta_sky_mean = round(target["skyMean"] - ref["skyMean"], 2)
    delta_sky_p90 = round(target["skyP90"] - ref["skyP90"], 1)
    delta_shadow_mean = round(target["shadowMean"] - ref["shadowMean"], 2)

    warnings: list[str] = []
    if std_ratio < STD_RATIO_MIN_WARN:
        warnings.append(f"contrast_collapse(std_ratio={std_ratio:.2f})")
    elif std_ratio > STD_RATIO_MAX_WARN:
        warnings.append(f"contrast_excess(std_ratio={std_ratio:.2f})")
    if abs(delta_sky_mean) > SKY_DELTA_WARN:
        warnings.append(f"sky_shift(dSky={delta_sky_mean:+.1f})")
    if abs(delta_p10) > SHADOW_P10_DELTA_WARN:
        warnings.append(f"shadow_shift(dP10={delta_p10:+.1f})")

    return {
        "deltaMean": delta_mean,
        "deltaStd": delta_std,
        "stdRatio": std_ratio,
        "deltaP10": delta_p10,
        "deltaP50": delta_p50,
        "deltaP90": delta_p90,
        "deltaSkyMean": delta_sky_mean,
        "deltaSkyP90": delta_sky_p90,
        "deltaShadowMean": delta_shadow_mean,
        "warnings": warnings,
    }


def format_banner_lines(
    capture_config: dict[str, object] | None,
    preset_label: str,
    column_labels: list[str],
    full_w: int,
    full_h: int,
    max_chars: int,
) -> list[str]:
    if not capture_config:
        return [
            f"ETGold Gallery Review | Preset: {preset_label} | {full_w}x{full_h} | "
            f"Columns: {' | '.join(column_labels)}"
        ]

    mode = str(capture_config.get("captureMode", "offline"))
    mode_desc = "server (etlded)" if mode == "server" else "offline (--map)"
    fov = capture_config.get("fov", 90)

    hd = capture_config.get("hdPack")
    if isinstance(hd, dict) and hd.get("enabled"):
        hd_name = hd.get("name") or "pk3"
        hd_status = hd.get("mountedStatus") or "configured"
        hd_str = f"ON ({hd_name}, {hd_status})"
    else:
        hd_str = "OFF"

    pbr = capture_config.get("pbrSidecars")
    if isinstance(pbr, dict) and pbr.get("enabled"):
        pbr_files = pbr.get("files", 0)
        pbr_str = f"ON ({pbr_files} files)"
    else:
        pbr_str = "OFF"

    vl = capture_config.get("visualLab")
    if isinstance(vl, dict) and vl.get("enabled"):
        flags = vl.get("flags")
        if isinstance(flags, dict) and flags:
            flag_str = ", ".join(f"{k}={v}" for k, v in sorted(flags.items()))
            vl_str = f"ON [{flag_str}]"
        else:
            vl_str = "ON [r_expEnabled=1]"
    else:
        vl_str = "OFF"

    settle = capture_config.get("settleSecs", 0)
    w_settle = capture_config.get("weatherSettleSecs", settle)
    settle_str = f"{settle}s (weather: {w_settle}s)"

    raw_lines = [
        f"ETGold Gallery Review | Mode: {mode_desc} | {full_w}x{full_h} FOV {fov} | "
        f"Columns: {' | '.join(column_labels)}",
        f"HD Pack: {hd_str} | PBR Sidecars: {pbr_str} | Settle: {settle_str}",
        f"Visual Lab: {vl_str}",
    ]
    wrapped: list[str] = []
    width = max(60, max_chars)
    for line in raw_lines:
        wrapped.extend(textwrap.wrap(line, width=width) or [""])
    return wrapped


def format_tile_metrics(
    metrics: dict[str, float] | None,
    delta: dict[str, object] | None = None,
) -> tuple[str, bool]:
    if not metrics:
        return ("", False)
    base = (
        f"p10={metrics['p10']:.0f} p50={metrics['p50']:.0f} p90={metrics['p90']:.0f} "
        f"std={metrics['std']:.1f} sky={metrics['skyMean']:.0f}"
    )
    if not delta:
        return (base, False)
    d_std = float(delta["deltaStd"])
    d_sky = float(delta["deltaSkyMean"])
    d_p10 = float(delta["deltaP10"])
    warns = delta.get("warnings")
    has_warn = isinstance(warns, list) and len(warns) > 0
    suffix = f" | dStd={d_std:+.1f} dSky={d_sky:+.1f} dP10={d_p10:+.0f}"
    if has_warn:
        suffix += " [WARN]"
    return (base + suffix, has_warn)


def build_review_sheet(
    rows: list[dict[str, object]],
    out_path: Path,
    preset_label: str,
    capture_config: dict[str, object] | None,
    full_w: int,
    full_h: int,
    thumb_w: int = 640,
) -> None:
    if not rows:
        return
    has_etl = any(r.get("etlegacy_img") is not None for r in rows)
    has_classic = any(r.get("classic_img") is not None for r in rows)

    # Column specs: (key, label, title_color)
    if has_classic and has_etl:
        # 3-column review mode requested by Issue #8: ET:Legacy | ETGold Classic | ETGold Ultra
        columns = [
            ("etlegacy", "ET:Legacy", (185, 195, 180)),
            ("classic", "ETGold Classic", (210, 220, 235)),
            ("etgold", f"ETGold {preset_label}", (235, 220, 175)),
        ]
    elif has_classic:
        columns = [
            ("classic", "ETGold Classic", (210, 220, 235)),
            ("etgold", f"ETGold {preset_label}", (235, 220, 175)),
        ]
    elif has_etl:
        columns = [
            ("etgold", f"ETGold {preset_label}", (235, 220, 175)),
            ("etlegacy", "ET:Legacy", (185, 195, 180)),
        ]
    else:
        columns = [
            ("etgold", f"ETGold {preset_label}", (235, 220, 175)),
        ]

    pad = 12
    tile_header_h = 38
    sample = rows[0]["etgold_img"]
    assert isinstance(sample, Image.Image)
    thumb_h = max(1, round(thumb_w * sample.height / sample.width))
    cols = len(columns)
    sheet_w = cols * thumb_w + (cols + 1) * pad

    banner_lines = format_banner_lines(
        capture_config,
        preset_label,
        [label for _, label, _ in columns],
        full_w,
        full_h,
        max_chars=(sheet_w - 2 * pad - 16) // 6,
    )
    line_h = 15
    banner_h = len(banner_lines) * line_h + 14

    row_h = tile_header_h + thumb_h + pad
    sheet_h = pad + banner_h + pad + len(rows) * row_h

    sheet = Image.new("RGB", (sheet_w, sheet_h), (19, 23, 18))
    draw = ImageDraw.Draw(sheet)
    font = ImageFont.load_default()

    # Draw top configuration banner.
    draw.rectangle([pad, pad, sheet_w - pad, pad + banner_h], fill=(24, 30, 22), outline=(62, 74, 56))
    for i, text in enumerate(banner_lines):
        color = (235, 220, 175) if i == 0 else (190, 205, 185)
        draw.text((pad + 10, pad + 7 + i * line_h), text, fill=color, font=font)

    grid_top = pad + banner_h + pad
    for idx, row in enumerate(rows):
        y = grid_top + idx * row_h
        shot_id = str(row["id"])
        title = str(row["title"])
        for col_idx, (col_key, col_label, title_color) in enumerate(columns):
            x = pad + col_idx * (thumb_w + pad)
            img = row.get(f"{col_key}_img")
            metrics = row.get(f"{col_key}_metrics")
            delta = row.get(f"{col_key}_delta")

            sub_text, has_warn = format_tile_metrics(
                metrics if isinstance(metrics, dict) else None,
                delta if isinstance(delta, dict) else None,
            )
            hdr_fill = (52, 30, 24) if has_warn else (28, 34, 26)
            sub_color = (255, 180, 120) if has_warn else (165, 180, 160)

            draw.rectangle([x, y, x + thumb_w, y + tile_header_h], fill=hdr_fill)
            draw.text(
                (x + 8, y + 5),
                f"{title} ({shot_id}) - {col_label}",
                fill=title_color,
                font=font,
            )
            if sub_text:
                draw.text((x + 8, y + 21), sub_text, fill=sub_color, font=font)

            if isinstance(img, Image.Image):
                sheet.paste(resize_cover(img, thumb_w, thumb_h), (x, y + tile_header_h))
            else:
                draw.rectangle(
                    [x, y + tile_header_h, x + thumb_w, y + tile_header_h + thumb_h],
                    fill=(24, 26, 24),
                )
                draw.text(
                    (x + 12, y + tile_header_h + 12),
                    f"Missing {col_label} capture",
                    fill=(180, 120, 110),
                    font=font,
                )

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
    if key in ("etgold", "et_gold", "et-gold", "et gold", "ultra", "enhanced"):
        return "Ultra" if key == "ultra" else "ET Gold"
    return preset.capitalize()


def print_metrics_summary(
    review_rows: list[dict[str, object]], preset_label: str
) -> dict[str, object]:
    """Print per-map luma percentiles, std-dev, and sky/shadow delta table and return summary."""
    print("\n==> Luma / Contrast Sanity Metrics (0-255 Rec.601 luma)")
    header = (
        f"  {'ID':<10} {'Column':<15} {'p10':>5} {'p50':>5} {'p90':>5} "
        f"{'std':>6} {'sky':>6} {'shd':>6} | {'dStd':>6} {'stdR':>5} {'dSky':>6} {'dP10':>5}  Status"
    )
    print(header)
    print("  " + "-" * (len(header) - 2))

    warning_records: list[dict[str, object]] = []
    for row in review_rows:
        shot_id = str(row["id"])
        entries: list[tuple[str, dict[str, float] | None, dict[str, object] | None]] = [
            ("ET:Legacy", row.get("etlegacy_metrics"), None),
            ("ETGold Classic", row.get("classic_metrics"), row.get("classic_delta")),
            (f"ETGold {preset_label}", row.get("etgold_metrics"), row.get("etgold_delta")),
        ]
        for col_label, m, d in entries:
            if not isinstance(m, dict):
                continue
            if isinstance(d, dict):
                warns = d.get("warnings")
                warn_list = warns if isinstance(warns, list) else []
                status = "WARN: " + ", ".join(str(w) for w in warn_list) if warn_list else "ok"
                if warn_list:
                    warning_records.append(
                        {"id": shot_id, "column": col_label, "warnings": warn_list}
                    )
                delta_str = (
                    f"{float(d['deltaStd']):+6.1f} {float(d['stdRatio']):5.2f} "
                    f"{float(d['deltaSkyMean']):+6.1f} {float(d['deltaP10']):+5.1f}  {status}"
                )
            else:
                delta_str = f"{'-':>6} {'-':>5} {'-':>6} {'-':>5}  ref"
            print(
                f"  {shot_id:<10} {col_label:<15} {m['p10']:5.1f} {m['p50']:5.1f} {m['p90']:5.1f} "
                f"{m['std']:6.1f} {m['skyMean']:6.1f} {m['shadowMean']:6.1f} | {delta_str}"
            )

    if warning_records:
        print(f"  -> {len(warning_records)} luma/contrast warning(s) flagged above.")
    else:
        print("  -> All captured maps within luma/contrast sanity thresholds.")
    print()

    return {
        "thresholds": {
            "stdRatioMin": STD_RATIO_MIN_WARN,
            "stdRatioMax": STD_RATIO_MAX_WARN,
            "skyDeltaMax": SKY_DELTA_WARN,
            "shadowP10DeltaMax": SHADOW_P10_DELTA_WARN,
        },
        "warningCount": len(warning_records),
        "warnings": warning_records,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Optimize ETGold gallery captures for the web.")
    parser.add_argument("--viewpoints", type=Path, required=True)
    parser.add_argument("--refresh-from", type=Path, default=None)
    parser.add_argument("--emit-resolved", action="store_true")
    parser.add_argument("--etgold-dir", type=Path, default=None)
    parser.add_argument("--classic-dir", type=Path, default=None)
    parser.add_argument("--etlegacy-dir", type=Path, default=None)
    parser.add_argument("--videos-dir", type=Path, default=None)
    parser.add_argument("--video-layout", default="stacked-vertical")
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--asset-prefix", default="assets/gallery")
    parser.add_argument("--preset", default="etgold")
    parser.add_argument("--capture-config", type=Path, default=None)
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

    capture_config: dict[str, object] | None = None
    if args.capture_config is not None and args.capture_config.is_file():
        capture_config = json.loads(args.capture_config.read_text(encoding="utf-8"))

    args.out_dir.mkdir(parents=True, exist_ok=True)
    prefix = args.asset_prefix.rstrip("/")
    thumb_h = max(1, round(args.thumb_width * args.full_height / args.full_width))

    items: list[dict[str, object]] = []
    review_rows: list[dict[str, object]] = []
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
        etg_metrics = compute_image_metrics(etg_full)

        etg_name = f"{shot_id}-etgold.webp"
        etg_thumb_name = f"{shot_id}-etgold-thumb.webp"
        etg_bytes = save_webp(etg_full, args.out_dir / etg_name, args.quality)
        save_webp(etg_thumb, args.out_dir / etg_thumb_name, args.thumb_quality)

        classic_full: Image.Image | None = None
        classic_name: str | None = None
        classic_thumb_name: str | None = None
        classic_metrics: dict[str, float] | None = None
        classic_bytes = 0
        if args.classic_dir is not None:
            classic_path = find_image(args.classic_dir, shot_id)
            if classic_path is not None:
                classic_img = Image.open(classic_path).convert("RGB")
                classic_full = resize_cover(classic_img, args.full_width, args.full_height)
                classic_thumb = resize_cover(classic_full, args.thumb_width, thumb_h)
                classic_metrics = compute_image_metrics(classic_full)
                classic_name = f"{shot_id}-classic.webp"
                classic_thumb_name = f"{shot_id}-classic-thumb.webp"
                classic_bytes = save_webp(classic_full, args.out_dir / classic_name, args.quality)
                save_webp(classic_thumb, args.out_dir / classic_thumb_name, args.thumb_quality)
            else:
                missing.append(f"classic:{shot_id}")

        etl_full: Image.Image | None = None
        etl_name: str | None = None
        etl_thumb_name: str | None = None
        etl_metrics: dict[str, float] | None = None
        etl_bytes = 0
        if args.etlegacy_dir is not None:
            etl_path = find_image(args.etlegacy_dir, shot_id)
            if etl_path is not None:
                etl_img = Image.open(etl_path).convert("RGB")
                etl_full = resize_cover(etl_img, args.full_width, args.full_height)
                etl_thumb = resize_cover(etl_full, args.thumb_width, thumb_h)
                etl_metrics = compute_image_metrics(etl_full)
                etl_name = f"{shot_id}-etlegacy.webp"
                etl_thumb_name = f"{shot_id}-etlegacy-thumb.webp"
                etl_bytes = save_webp(etl_full, args.out_dir / etl_name, args.quality)
                save_webp(etl_thumb, args.out_dir / etl_thumb_name, args.thumb_quality)

        etg_delta = (
            compute_comparison_deltas(etg_metrics, etl_metrics)
            if etl_metrics is not None
            else None
        )
        classic_delta = (
            compute_comparison_deltas(classic_metrics, etl_metrics)
            if (classic_metrics is not None and etl_metrics is not None)
            else None
        )

        item_metrics: dict[str, object] = {"etgold": etg_metrics}
        if classic_metrics is not None:
            item_metrics["etgoldClassic"] = classic_metrics
        if etl_metrics is not None:
            item_metrics["etlegacy"] = etl_metrics
        if etg_delta is not None:
            item_metrics["etgoldVsEtlegacy"] = etg_delta
        if classic_delta is not None:
            item_metrics["classicVsEtlegacy"] = classic_delta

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
            "metrics": item_metrics,
        }
        if classic_name is not None and classic_thumb_name is not None:
            item["etgoldClassic"] = f"{prefix}/{classic_name}"
            item["etgoldClassicThumb"] = f"{prefix}/{classic_thumb_name}"
        if etl_name is not None and etl_thumb_name is not None:
            item["etlegacy"] = f"{prefix}/{etl_name}"
            item["etlegacyThumb"] = f"{prefix}/{etl_thumb_name}"

        video_bytes = 0
        if args.videos_dir is not None and args.videos_dir.is_dir():
            video_cand = args.videos_dir / f"{shot_id}-compare.mp4"
            if video_cand.is_file() and video_cand.stat().st_size > 0:
                video_name = video_cand.name
                video_dest = args.out_dir / video_name
                if video_cand.resolve() != video_dest.resolve():
                    shutil.copy2(video_cand, video_dest)
                video_bytes = video_dest.stat().st_size
                item["video"] = f"{prefix}/{video_name}"
                item["videoLayout"] = args.video_layout

        items.append(item)
        review_rows.append(
            {
                "id": shot_id,
                "title": str(row["title"]),
                "etgold_img": etg_full,
                "etgold_metrics": etg_metrics,
                "etgold_delta": etg_delta,
                "classic_img": classic_full,
                "classic_metrics": classic_metrics,
                "classic_delta": classic_delta,
                "etlegacy_img": etl_full,
                "etlegacy_metrics": etl_metrics,
            }
        )
        classic_info = f", classic={classic_bytes / 1024:.0f} KB" if classic_bytes else ""
        etl_info = f", etlegacy={etl_bytes / 1024:.0f} KB" if etl_bytes else ""
        video_info = f", video={video_bytes / (1024 * 1024):.2f} MB" if video_bytes else ""
        print(f"  [ok] {shot_id}: etgold={etg_bytes / 1024:.0f} KB{classic_info}{etl_info}{video_info}")

    if not items:
        sys.exit(f"ERROR: no screenshots converted (missing: {', '.join(missing)})")

    preset_label = format_preset_label(args.preset)
    # In 3-column review mode label the primary ETGold column "Ultra" when comparing against Classic.
    review_preset_label = (
        "Ultra"
        if (args.classic_dir is not None and args.preset.strip().lower() in ("etgold", "ultra", "enhanced"))
        else preset_label
    )
    metrics_summary = print_metrics_summary(review_rows, review_preset_label)

    manifest: dict[str, object] = {
        "preset": args.preset,
        "presetLabel": preset_label,
        "width": args.full_width,
        "height": args.full_height,
        "items": items,
        "metricsSummary": metrics_summary,
    }
    if capture_config is not None:
        # Omit local machine filesystem paths from the web-published gallery.json manifest.
        public_cfg = json.loads(json.dumps(capture_config))
        for section in ("hdPack", "pbrSidecars"):
            if isinstance(public_cfg.get(section), dict):
                public_cfg[section].pop("path", None)
        manifest["captureConfig"] = public_cfg

    manifest_path = args.out_dir / "gallery.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {manifest_path} ({len(items)} item(s))")

    if args.review_sheet is not None:
        build_review_sheet(
            review_rows,
            args.review_sheet,
            review_preset_label,
            capture_config,
            args.full_width,
            args.full_height,
        )
        print(f"Wrote review sheet: {args.review_sheet}")

    if missing:
        print(f"WARN: missing raw captures: {', '.join(missing)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
