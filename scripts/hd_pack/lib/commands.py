"""Queue runtime subcommands: `status`, `next`, `finalize`, `fail`, `fallback-procedural`."""

from __future__ import annotations

import argparse
import json
import shutil
import sys
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

import build_hd_pbr_pack as pipe
from .imaging import (
    bilateral_2d,
    cas_sharpen_luma,
    catmull_rom_resize,
    deblock_jpeg_8x8,
    dilate_rgb_into_transparent,
    hf_laplacian_std,
    oklab_color_lock,
    save_final_hd_image,
    seamless_edge_crossfade,
    stitch_ai_subtiles,
)
from .pbr import write_pbr_sidecars
from .state import atomic_write_json, load_state, state_lock, utc_now, write_progress_markdown


def cmd_status(args: argparse.Namespace) -> int:
    work_dir = args.work_dir.resolve()
    manifest, progress = load_state(work_dir)
    write_progress_markdown(work_dir, manifest, progress)
    print((work_dir / "PROGRESS.md").read_text(encoding="utf-8"))
    return 0


def cmd_next(args: argparse.Namespace) -> int:
    work_dir = args.work_dir.resolve()
    with state_lock(work_dir):
        manifest, progress = load_state(work_dir)

        if args.reclaim:
            for stem, rec in list(progress.items()):
                if rec.get("status") == "in_progress":
                    rec["status"] = "pending"
                    rec["updated_at"] = utc_now()

        claimed: list[dict[str, Any]] = []
        for it in manifest["items"]:
            if args.tier and int(it["tier"]) != args.tier:
                continue
            st = progress.get(it["stem"], {}).get("status", "pending")
            if st == "pending" or (args.retry_failed and st == "failed"):
                progress[it["stem"]] = {
                    "status": "in_progress",
                    "updated_at": utc_now(),
                }
                claimed.append(it)
                if len(claimed) >= args.count:
                    break

        atomic_write_json(work_dir / "progress.json", progress)
        write_progress_markdown(work_dir, manifest, progress)
    print(json.dumps(claimed, indent=2))
    return 0


def _load_ai_rgb_for_finalize(
    work_dir: Path,
    stem: str,
    it: dict[str, Any],
    args: argparse.Namespace,
    tw: int,
    th: int,
) -> tuple[np.ndarray, Path]:
    nx, ny = int(it["tile_pack"][0]), int(it["tile_pack"][1])
    wrap_pad = int(it["wrap_pad_px"])
    pre_w = int(it["pre_ai_size"][0])
    subtiles = it.get("subtiles") or []

    ai_tiles_map: dict[str, Path] = {}
    if getattr(args, "ai_tiles", None):
        raw_spec = str(args.ai_tiles)
        spec_path = Path(raw_spec).expanduser()
        if spec_path.is_file() and spec_path.suffix.lower() == ".json":
            mapping = json.loads(spec_path.read_text(encoding="utf-8"))
            for k, v in mapping.items():
                ai_tiles_map[str(k)] = Path(v).expanduser().resolve()
        else:
            for pair in raw_spec.split(","):
                if "=" in pair:
                    k, v = pair.split("=", 1)
                    ai_tiles_map[k.strip()] = Path(v.strip()).expanduser().resolve()

    if ai_tiles_map:
        if not subtiles:
            sys.exit(f"ERROR: --ai-tiles passed for item without subtiles: {stem}")
        saved_tiles: dict[str, Path] = {}
        for st in subtiles:
            tid = st["id"]
            src = ai_tiles_map.get(tid)
            if src is None or not src.is_file():
                sys.exit(f"ERROR: missing subtile '{tid}' for {stem}")
            dst = work_dir / "ai_raw" / f"{stem}__tile_{tid}{src.suffix.lower()}"
            dst.parent.mkdir(parents=True, exist_ok=True)
            if src != dst:
                shutil.copy2(src, dst)
            saved_tiles[tid] = dst
        ai_rgb = stitch_ai_subtiles(tw, th, subtiles, saved_tiles)
        ai_dst = work_dir / "ai_raw" / f"{stem}_stitched.png"
        ai_dst.parent.mkdir(parents=True, exist_ok=True)
        Image.fromarray(np.clip(np.round(ai_rgb * 255.0), 0, 255).astype(np.uint8), "RGB").save(
            ai_dst, compress_level=4
        )
        return ai_rgb, ai_dst

    if not args.ai_raw:
        sys.exit("ERROR: either --ai-raw or --ai-tiles is required")
    ai_src = Path(args.ai_raw).expanduser().resolve()
    if not ai_src.is_file():
        sys.exit(f"ERROR: --ai-raw file not found: {ai_src}")

    # Copy raw AI output into persistent ai_raw/
    ai_dst = work_dir / "ai_raw" / f"{stem}{ai_src.suffix.lower()}"
    ai_dst.parent.mkdir(parents=True, exist_ok=True)
    if ai_src != ai_dst:
        shutil.copy2(ai_src, ai_dst)

    ai_im = Image.open(ai_dst).convert("RGB")
    aw, ah = ai_im.size

    # 1. Un-pad toroidal border if pre-AI input was wrap-padded
    if wrap_pad > 0 and pre_w > 0:
        frac = wrap_pad / float(pre_w)
        px = int(round(aw * frac))
        py = int(round(ah * frac))
        ai_im = ai_im.crop((px, py, aw - px, ah - py))
        aw, ah = ai_im.size

    # 2. Un-pack repeated 1:1 square strip/panel grid back to single tile aspect ratio
    if nx > 1 or ny > 1:
        # Pick the center-ish tile to avoid outer frame edge quirks when nx>=3 or ny>=3
        tx = nx // 2 if nx >= 3 else 0
        ty = ny // 2 if ny >= 3 else 0
        x0 = int(round(aw * tx / nx))
        x1 = int(round(aw * (tx + 1) / nx))
        y0 = int(round(ah * ty / ny))
        y1 = int(round(ah * (ty + 1) / ny))
        ai_im = ai_im.crop((x0, y0, x1, y1))

    ai_resized = ai_im.resize((tw, th), Image.Resampling.LANCZOS)
    return np.asarray(ai_resized, dtype=np.float32) / 255.0, ai_dst


def cmd_finalize(args: argparse.Namespace) -> int:
    work_dir = args.work_dir.resolve()
    manifest, progress = load_state(work_dir)
    item_map = {it["stem"]: it for it in manifest["items"]}
    stem = args.stem
    if stem not in item_map:
        sys.exit(f"ERROR: unknown stem: {stem}")
    it = item_map[stem]

    stock_im = Image.open(it["stock_path"]).convert("RGBA")
    stock_rgba = np.asarray(stock_im, dtype=np.uint8)
    sw, sh = stock_im.size
    tw, th = int(it["target_size"][0]), int(it["target_size"][1])
    has_alpha = bool(
        it["has_alpha"]
        and (stock_rgba[..., 3] < 250).any()
        and (stock_rgba[..., 3] > 12).any()
    )
    tiling = bool(it["is_tiling"])

    ai_rgb, ai_dst = _load_ai_rgb_for_finalize(work_dir, stem, it, args, tw, th)

    # 3. OKLab frequency-separation color lock (wrap for seamless tiles, nearest for UV props)
    final_rgb = oklab_color_lock(stock_rgba, ai_rgb, sw, sh, tw, th, has_alpha=has_alpha, tiling=tiling)

    # 4. Seamless edge crossfade (4px cosine blend) for tiling world textures to guarantee 0 seam
    if tiling and tw >= 64 and th >= 64:
        final_rgb = seamless_edge_crossfade(final_rgb, border_px=4)

    # 5. Alpha preservation + exact 0/255 pinning for cutout textures
    final_rgba, final_hd_path = save_final_hd_image(work_dir, stem, final_rgb, stock_im, tw, th, has_alpha)

    # 6. Paired PBR sidecars (_n, _orm, _h)
    pbr_paths: list[str] = []
    if it.get("pbr_eligible", False):
        profile = pipe.PROFILES.get(it["material_class"], pipe.PROFILES["generic"])
        pbr_paths = write_pbr_sidecars(
            work_dir, stem, final_rgba, profile, is_tiling=tiling, sidecar_stem=stem
        )

    # 7. Metrics (drift + HF sharpness gain vs Lanczos stock)
    metrics = pipe.measure_color_drift(stock_rgba, final_rgba)
    lanc_hf = hf_laplacian_std(stock_im.convert("RGB").resize((tw, th), Image.Resampling.LANCZOS))
    final_hf = hf_laplacian_std(Image.fromarray(final_rgb, "RGB"))
    metrics["hf_ratio"] = round(final_hf / max(lanc_hf, 1e-4), 2)

    with state_lock(work_dir):
        manifest, progress = load_state(work_dir)
        progress[stem] = {
            "status": "done",
            "updated_at": utc_now(),
            "ai_raw": str(ai_dst),
            "final_hd": str(final_hd_path),
            "pbr": pbr_paths,
            "metrics": metrics,
        }
        atomic_write_json(work_dir / "progress.json", progress)
        write_progress_markdown(work_dir, manifest, progress)
    print(
        f"DONE {stem} [{sw}x{sh} -> {tw}x{th}] | "
        f"RGB MAE={metrics['rgb_mae']:.2f} OKLab dE={metrics['oklab_de']:.4f} "
        f"LumaShift={metrics['luma_shift']:.2f} HF={metrics['hf_ratio']:.2f}x"
    )
    return 0


def cmd_fail(args: argparse.Namespace) -> int:
    work_dir = args.work_dir.resolve()
    status = "content_filtered" if getattr(args, "permanent", False) else "failed"
    with state_lock(work_dir):
        manifest, progress = load_state(work_dir)
        progress[args.stem] = {
            "status": status,
            "updated_at": utc_now(),
            "error": args.reason,
        }
        atomic_write_json(work_dir / "progress.json", progress)
        write_progress_markdown(work_dir, manifest, progress)
    print(f"{status.upper()} {args.stem}: {args.reason}")
    return 0


def cmd_fallback_procedural(args: argparse.Namespace) -> int:
    """Upgrades content_filtered textures (e.g. historical WWII emblems) via pure palette-locked
    Catmull-Rom + luma CAS + subtle material micro-grain + paired PBR sidecars."""
    work_dir = args.work_dir.resolve()
    manifest, progress = load_state(work_dir)
    item_map = {it["stem"]: it for it in manifest["items"]}
    targets = [
        stem
        for stem, rec in progress.items()
        if rec.get("status") == "content_filtered"
        or (args.overwrite and rec.get("status") == "done_procedural")
    ]
    if not targets:
        print("No content_filtered items to process.")
        return 0

    for stem in sorted(targets):
        it = item_map.get(stem)
        if not it:
            continue
        stock_im = Image.open(it["stock_path"]).convert("RGBA")
        stock_rgba = np.asarray(stock_im, dtype=np.uint8)
        sw, sh = stock_im.size
        tw, th = int(it["target_size"][0]), int(it["target_size"][1])
        has_alpha = bool(
            it["has_alpha"] and (stock_rgba[..., 3] < 250).any() and (stock_rgba[..., 3] > 12).any()
        )
        tiling = bool(it["is_tiling"])
        profile = pipe.PROFILES.get(it["material_class"], pipe.PROFILES["generic"])

        rgb_u8 = dilate_rgb_into_transparent(stock_rgba) if has_alpha else stock_rgba[..., :3]
        lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(rgb_u8.astype(np.float32) / 255.0))
        L, a, b = lab[..., 0], lab[..., 1], lab[..., 2]
        if it.get("is_jpeg", False):
            L = deblock_jpeg_8x8(L, threshold=0.028, strength=0.65)
            L = bilateral_2d(L, radius=2, sigma_s=1.25, sigma_r=0.015)
            a = bilateral_2d(a, radius=2, sigma_s=1.9, sigma_r=0.020)
            b = bilateral_2d(b, radius=2, sigma_s=1.9, sigma_r=0.020)
        lab_up = catmull_rom_resize(np.stack((L, a, b), axis=-1), th, tw)
        L_up = cas_sharpen_luma(np.clip(lab_up[..., 0], 0.0, 1.0), sharpness=0.72)
        seed = (hash(stem) & 0xFFFF_FFFF) ^ 0xE760_FB00
        grain = pipe.synthesize_zero_mean_grain(th, tw, profile, seed) * 0.55
        L_up = np.clip(L_up + grain, 0.0, 1.0)
        L_up = np.clip(L_up + (L.mean() - L_up.mean()), 0.0, 1.0)

        out_lin = pipe.oklab_to_linear_rgb(np.stack((L_up, lab_up[..., 1], lab_up[..., 2]), axis=-1))
        final_rgb = np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)

        final_rgba, final_hd_path = save_final_hd_image(
            work_dir, stem, final_rgb, stock_im, tw, th, has_alpha
        )

        pbr_paths: list[str] = []
        if it.get("pbr_eligible", False):
            pbr_paths = write_pbr_sidecars(
                work_dir, stem, final_rgba, profile, is_tiling=tiling, sidecar_stem=""
            )

        metrics = pipe.measure_color_drift(stock_rgba, final_rgba)
        lanc_hf = hf_laplacian_std(stock_im.convert("RGB").resize((tw, th), Image.Resampling.LANCZOS))
        final_hf = hf_laplacian_std(Image.fromarray(final_rgb, "RGB"))
        metrics["hf_ratio"] = round(final_hf / max(lanc_hf, 1e-4), 2)

        with state_lock(work_dir):
            manifest, progress = load_state(work_dir)
            progress[stem] = {
                "status": "done_procedural",
                "updated_at": utc_now(),
                "final_hd": str(final_hd_path),
                "pbr": pbr_paths,
                "metrics": metrics,
                "note": "non-AI Catmull-Rom + CAS + grain fallback for content_filtered texture",
            }
            atomic_write_json(work_dir / "progress.json", progress)
            write_progress_markdown(work_dir, manifest, progress)
        print(
            f"DONE_PROCEDURAL {stem} [{sw}x{sh} -> {tw}x{th}] | "
            f"MAE={metrics['rgb_mae']:.2f} Luma={metrics['luma_shift']:.2f} HF={metrics['hf_ratio']:.2f}x"
        )
    return 0
