#!/usr/bin/env python3
"""Resumable, prioritized AI HD texture rebuild queue for ETGold.

Persists all state, extracted stock references, palette-locked pre-AI inputs, raw AI outputs,
color-locked final HD textures, and paired PBR sidecars in a work directory outside the git repo
(default: `/mnt/Rusty/etgold_hd_rebuild`) so any future session can resume cleanly after a crash
or context reset.

Usage:
  # 1. Initialize manifest, extract stock, pre-condition all pre-AI inputs, and write PROGRESS.md:
  python3 scripts/hd_pack/rebuild_queue.py init \\
      --work-dir /mnt/Rusty/etgold_hd_rebuild \\
      --pak0 ~/etlegacy/etmain/pak0.pk3 \\
      --baseline-hd-pk3 /tmp/etg-ren-shot2-3rmv21og/etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3

  # 2. Inspect progress / resume status:
  python3 scripts/hd_pack/rebuild_queue.py status --work-dir /mnt/Rusty/etgold_hd_rebuild

  # 3. Claim the next batch of pending textures (auto-reclaims stale in_progress items on --reclaim):
  python3 scripts/hd_pack/rebuild_queue.py next --work-dir /mnt/Rusty/etgold_hd_rebuild --count 6

  # 4. Finalize a completed AI output (crop/unpad, OKLab color-lock, alpha restore, PBR sidecars):
  python3 scripts/hd_pack/rebuild_queue.py finalize \\
      --work-dir /mnt/Rusty/etgold_hd_rebuild \\
      --stem textures/props/box_m05 \\
      --ai-raw /path/to/generated.jpg

  # 5. Mark a failed item so it can be retried later:
  python3 scripts/hd_pack/rebuild_queue.py fail --work-dir /mnt/Rusty/etgold_hd_rebuild --stem ... --reason "..."

  # 6. Build a visual contact sheet of recently completed textures:
  python3 scripts/hd_pack/rebuild_queue.py sheet --work-dir /mnt/Rusty/etgold_hd_rebuild --last 12

  # 7. Package rebuilt HD textures + Poly Haven CC0 pack (+ optional baseline fallback) into .pk3:
  python3 scripts/hd_pack/rebuild_queue.py pack --work-dir /mnt/Rusty/etgold_hd_rebuild --out-hd-pk3 ...
"""

from __future__ import annotations

import argparse
import datetime as dt
import fcntl
import json
import os
import shutil
import sys
import zipfile
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image, ImageDraw

sys.path.insert(0, str(Path(__file__).resolve().parent))
import audit_map_coverage as amc
import build_hd_pbr_pack as pipe
from rebuild_images import (
    color_lock_remaster,
    procedural_upscale,
    save_texture,
    stitch_ai_subtiles,
)
from rebuild_manifest import (
    build_manifest_item,
    index_stock_images,
    is_hero_2k_atlas,
    is_skipped_stem,
    scan_stock_map_usage,
)


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, path)


def atomic_write_json(path: Path, data: Any) -> None:
    atomic_write_text(path, json.dumps(data, indent=2, sort_keys=False) + "\n")


def write_progress_markdown(work_dir: Path, manifest: dict[str, Any], progress: dict[str, Any]) -> None:
    items = manifest["items"]
    counts = {1: {"total": 0, "done": 0, "in_progress": 0, "failed": 0},
              2: {"total": 0, "done": 0, "in_progress": 0, "failed": 0},
              3: {"total": 0, "done": 0, "in_progress": 0, "failed": 0}}
    done_list: list[tuple[str, dict[str, Any]]] = []
    failed_list: list[tuple[str, dict[str, Any]]] = []
    pending_preview: list[str] = []

    for it in items:
        t = int(it["tier"])
        st = progress.get(it["stem"], {}).get("status", "pending")
        counts[t]["total"] += 1
        if st in ("done", "done_procedural"):
            counts[t]["done"] += 1
            done_list.append((it["stem"], progress[it["stem"]]))
        elif st == "in_progress":
            counts[t]["in_progress"] += 1
        elif st in ("failed", "content_filtered"):
            counts[t]["failed"] += 1
            failed_list.append((it["stem"], progress[it["stem"]]))
        elif len(pending_preview) < 12:
            pending_preview.append(f"T{t} ({len(it['maps'])}m) `{it['stem']}`")

    tot = sum(c["total"] for c in counts.values())
    tot_done = sum(c["done"] for c in counts.values())
    tot_ip = sum(c["in_progress"] for c in counts.values())
    tot_fail = sum(c["failed"] for c in counts.values())
    pct = 100.0 * tot_done / max(1, tot)

    done_list.sort(key=lambda x: x[1].get("updated_at", ""), reverse=True)

    lines = [
        "# ETGold HD Texture Pack Rebuild Progress",
        "",
        f"- **Updated:** `{utc_now()}`",
        f"- **Work dir:** `{work_dir}`",
        f"- **CC0 Photogrammetry preserved:** `{manifest['meta']['cc0_keep_count']}` (untouched)",
        f"- **Skipped FX/HUD/Skies/Lights:** `{manifest['meta']['skipped_count']}` (kept from baseline)",
        f"- **AI Rebuild Progress:** **`{tot_done} / {tot}` ({pct:.1f}%)** | in_progress=`{tot_ip}` | failed=`{tot_fail}`",
        "",
        "## Progress by Priority Tier",
        "",
        "| Tier | Description | Done | In Progress | Failed | Total |",
        "|------|-------------|-----:|------------:|-------:|------:|",
        f"| **Tier 1** | Shared across 3–6 stock maps | {counts[1]['done']} | {counts[1]['in_progress']} | {counts[1]['failed']} | {counts[1]['total']} |",
        f"| **Tier 2** | Used in 1–2 stock maps | {counts[2]['done']} | {counts[2]['in_progress']} | {counts[2]['failed']} | {counts[2]['total']} |",
        f"| **Tier 3** | Other non-CC0 baseline pack textures | {counts[3]['done']} | {counts[3]['in_progress']} | {counts[3]['failed']} | {counts[3]['total']} |",
        "",
        "## How to Resume in a New Session",
        "",
        "```bash",
        f"# 1. Check status & reclaim any stale in_progress items from a dead session:",
        f"python3 scripts/hd_pack/rebuild_queue.py next --work-dir {work_dir} --count 8 --reclaim",
        "",
        "# 2. For each claimed item, invoke image-generator on `pre_ai_path` with `prompt`, then:",
        f"python3 scripts/hd_pack/rebuild_queue.py finalize --work-dir {work_dir} --stem <STEM> --ai-raw <GENERATED_JPG>",
        "",
        "# 3. Periodically review a contact sheet of completed textures:",
        f"python3 scripts/hd_pack/rebuild_queue.py sheet --work-dir {work_dir} --last 12",
        "```",
        "",
        "## Recently Completed (latest 15)",
        "",
    ]
    if done_list:
        lines.append("| Stem | RGB MAE | LumaShift | HF Gain vs Lanczos | Updated |")
        lines.append("|------|--------:|----------:|-------------------:|---------|")
        for stem, rec in done_list[:15]:
            m = rec.get("metrics", {})
            lines.append(
                f"| `{stem}` | {m.get('rgb_mae', 0):.2f} | {m.get('luma_shift', 0):.2f} | "
                f"{m.get('hf_ratio', 0):.2f}x | {rec.get('updated_at', '')} |"
            )
    else:
        lines.append("_None yet._")

    lines.extend(["", "## Next Up", ""])
    for p in pending_preview:
        lines.append(f"- {p}")

    if failed_list:
        lines.extend(["", "## Failed (needs retry)", ""])
        for stem, rec in failed_list[:20]:
            lines.append(f"- `{stem}`: {rec.get('error', 'unknown')}")

    atomic_write_text(work_dir / "PROGRESS.md", "\n".join(lines) + "\n")


def cmd_init(args: argparse.Namespace) -> int:
    work_dir: Path = args.work_dir.resolve()
    pak0: Path = args.pak0.expanduser().resolve()
    if not pak0.is_file():
        sys.exit(f"ERROR: pak0 not found: {pak0}")

    cc0_map_path = Path(__file__).resolve().parent / "stock_maps_cc0_map.json"
    cc0_stems = set(json.loads(cc0_map_path.read_text(encoding="utf-8"))["mappings"])

    baseline_stems: set[str] = set()
    if args.baseline_hd_pk3 and args.baseline_hd_pk3.is_file():
        with zipfile.ZipFile(args.baseline_hd_pk3) as zh:
            baseline_stems = {
                amc.stem_of(n)
                for n in zh.namelist()
                if n.lower().endswith((".jpg", ".jpeg", ".png", ".webp"))
            }

    (work_dir / "ai_raw").mkdir(parents=True, exist_ok=True)
    (work_dir / "final_hd").mkdir(parents=True, exist_ok=True)
    (work_dir / "pbr").mkdir(parents=True, exist_ok=True)
    (work_dir / "sheets").mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(pak0) as zp:
        pak_imgs = index_stock_images(zp)
        map_usage = scan_stock_map_usage(zp, pak_imgs, cc0_stems)

        t1 = sorted(
            [t for t, ms in map_usage.items() if len(ms) >= 3 and not is_skipped_stem(t)],
            key=lambda x: (-len(map_usage[x]), x),
        )
        t2 = sorted(
            [t for t, ms in map_usage.items() if 1 <= len(ms) <= 2 and not is_skipped_stem(t)],
            key=lambda x: (-len(map_usage[x]), x),
        )
        t3 = sorted(
            [
                t
                for t in baseline_stems
                if t in pak_imgs and t not in cc0_stems and t not in map_usage and not is_skipped_stem(t)
            ]
        )
        skipped_stems = sorted(
            [
                t
                for t in (set(map_usage) | baseline_stems)
                if t in pak_imgs and t not in cc0_stems and is_skipped_stem(t)
            ]
        )

        ordered = [(1, s) for s in t1] + [(2, s) for s in t2] + [(3, s) for s in t3]
        print(
            f"Initializing {len(ordered)} textures (T1={len(t1)}, T2={len(t2)}, T3={len(t3)}; "
            f"CC0 keep={len(cc0_stems)}, skipped={len(skipped_stems)})..."
        )

        items: list[dict[str, Any]] = []
        for idx, (tier, stem) in enumerate(ordered, 1):
            pak_entry = pak_imgs[stem]
            rec = build_manifest_item(
                work_dir=work_dir,
                stem=stem,
                pak_entry=pak_entry,
                raw_bytes=zp.read(pak_entry),
                tier=tier,
                maps=map_usage.get(stem, []),
                max_dim=args.max_dim,
                overwrite_pre_ai=args.overwrite_pre_ai,
            )
            if rec is not None:
                items.append(rec)
            if idx % 100 == 0 or idx == len(ordered):
                print(f"  pre-conditioned {idx}/{len(ordered)}...", flush=True)

    manifest = {
        "meta": {
            "created_at": utc_now(),
            "pak0": str(pak0),
            "baseline_hd_pk3": str(args.baseline_hd_pk3.resolve()) if args.baseline_hd_pk3 else None,
            "max_dim": args.max_dim,
            "cc0_keep_count": len(cc0_stems),
            "skipped_count": len(skipped_stems),
            "total_items": len(items),
        },
        "cc0_keep": sorted(cc0_stems),
        "skipped": skipped_stems,
        "items": items,
    }
    atomic_write_json(work_dir / "manifest.json", manifest)

    progress_path = work_dir / "progress.json"
    progress = json.loads(progress_path.read_text(encoding="utf-8")) if progress_path.is_file() else {}
    atomic_write_json(progress_path, progress)
    write_progress_markdown(work_dir, manifest, progress)
    print(f"Ready: {work_dir}/manifest.json ({len(items)} items), {work_dir}/PROGRESS.md")
    return 0


def cmd_upgrade_hero(args: argparse.Namespace) -> int:
    """In-place upgrade of an existing rebuild work directory:
    1. Refreshes map usage using the fixed MD3/MDC/skin/script/shader scanner.
    2. Upgrades hero >=512px mapobject & 1024px vehicle atlases to 2K overlapping subtiles +
       multi-material prompts and queues them as pending.
    3. Adds newly un-skipped 3D textures (smoke_bomb, smoke_grenade, models/players/hud/*) as pending.
    Preserves all other already-completed textures untouched.
    """
    work_dir = args.work_dir.resolve()
    manifest, progress = load_state(work_dir)
    pak0 = Path(args.pak0 or manifest["meta"]["pak0"]).expanduser().resolve()
    if not pak0.is_file():
        sys.exit(f"ERROR: pak0 not found: {pak0}")

    cc0_stems = set(manifest.get("cc0_keep", []))
    max_dim = int(manifest["meta"].get("max_dim", 1024))
    item_map = {it["stem"]: it for it in manifest["items"]}

    upgraded: list[str] = []
    added: list[str] = []

    with zipfile.ZipFile(pak0) as zp:
        pak_imgs = index_stock_images(zp)
        map_usage = scan_stock_map_usage(zp, pak_imgs, cc0_stems)

        # 1. Refresh maps & upgrade hero 2K atlases in existing manifest
        new_items: list[dict[str, Any]] = []
        for it in manifest["items"]:
            stem = it["stem"]
            merged_maps = sorted(set(it.get("maps", [])) | set(map_usage.get(stem, [])))
            it["maps"] = merged_maps
            sw, sh = int(it["stock_size"][0]), int(it["stock_size"][1])
            if is_hero_2k_atlas(stem, sw, sh):
                pak_entry = pak_imgs.get(stem, it["pak0_entry"])
                rec = build_manifest_item(
                    work_dir=work_dir,
                    stem=stem,
                    pak_entry=pak_entry,
                    raw_bytes=zp.read(pak_entry),
                    tier=1,  # prioritize hero 2K atlases first
                    maps=merged_maps,
                    max_dim=max_dim,
                    overwrite_pre_ai=True,
                )
                if rec is not None:
                    new_items.append(rec)
                    upgraded.append(stem)
                    progress[stem] = {"status": "pending", "updated_at": utc_now()}
                    continue
            new_items.append(it)

        # 2. Rescue any previously-skipped 3D textures (e.g. smoke_bomb, smoke_grenade, players/hud/*)
        old_skipped = list(manifest.get("skipped", []))
        still_skipped: list[str] = []
        for stem in old_skipped:
            if stem in item_map or stem not in pak_imgs or stem in cc0_stems:
                continue
            if is_skipped_stem(stem):
                still_skipped.append(stem)
                continue
            pak_entry = pak_imgs[stem]
            maps = map_usage.get(stem, [])
            tier = 1 if len(maps) >= 3 else (2 if maps else 3)
            rec = build_manifest_item(
                work_dir=work_dir,
                stem=stem,
                pak_entry=pak_entry,
                raw_bytes=zp.read(pak_entry),
                tier=tier,
                maps=maps,
                max_dim=max_dim,
                overwrite_pre_ai=True,
            )
            if rec is not None:
                new_items.append(rec)
                added.append(stem)
                progress[stem] = {"status": "pending", "updated_at": utc_now()}

        # 3. Also add any stock-map texture that wasn't in manifest, cc0, or skipped
        known = {it["stem"] for it in new_items} | cc0_stems | set(still_skipped)
        for stem, maps in sorted(map_usage.items()):
            if stem in known or stem not in pak_imgs or is_skipped_stem(stem):
                continue
            pak_entry = pak_imgs[stem]
            tier = 1 if len(maps) >= 3 else 2
            rec = build_manifest_item(
                work_dir=work_dir,
                stem=stem,
                pak_entry=pak_entry,
                raw_bytes=zp.read(pak_entry),
                tier=tier,
                maps=maps,
                max_dim=max_dim,
                overwrite_pre_ai=True,
            )
            if rec is not None:
                new_items.append(rec)
                added.append(stem)
                progress[stem] = {"status": "pending", "updated_at": utc_now()}

    manifest["items"] = new_items
    manifest["skipped"] = sorted(still_skipped)
    manifest["meta"]["skipped_count"] = len(still_skipped)
    manifest["meta"]["total_items"] = len(new_items)
    manifest["meta"]["upgraded_at"] = utc_now()

    with state_lock(work_dir):
        atomic_write_json(work_dir / "manifest.json", manifest)
        atomic_write_json(work_dir / "progress.json", progress)
        write_progress_markdown(work_dir, manifest, progress)

    print(
        f"Upgraded {len(upgraded)} hero 2K atlases and added {len(added)} newly rescued textures "
        f"(total pending={len(upgraded) + len(added)})."
    )
    for s in upgraded:
        print(f"  [HERO 2K] {s}")
    for s in added:
        print(f"  [ADDED]   {s}")
    return 0


@contextmanager
def state_lock(work_dir: Path):
    lock_path = work_dir / ".state.lock"
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with open(lock_path, "w", encoding="utf-8") as lf:
        fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(lf.fileno(), fcntl.LOCK_UN)


def load_state(work_dir: Path) -> tuple[dict[str, Any], dict[str, Any]]:
    manifest = json.loads((work_dir / "manifest.json").read_text(encoding="utf-8"))
    prog_path = work_dir / "progress.json"
    progress = json.loads(prog_path.read_text(encoding="utf-8")) if prog_path.is_file() else {}
    return manifest, progress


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
    nx, ny = int(it["tile_pack"][0]), int(it["tile_pack"][1])
    wrap_pad = int(it["wrap_pad_px"])
    pre_w = int(it["pre_ai_size"][0])
    has_alpha = bool(
        it["has_alpha"]
        and (stock_rgba[..., 3] < 250).any()
        and (stock_rgba[..., 3] > 12).any()
    )
    tiling = bool(it["is_tiling"])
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
    else:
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
        ai_rgb = np.asarray(ai_resized, dtype=np.float32) / 255.0

    final_rgb = color_lock_remaster(stock_rgba, ai_rgb, has_alpha, tiling)
    final_hd_path, pbr_paths, metrics = save_texture(
        work_dir, it, stock_im, final_rgb, has_alpha, pbr_stem_hint=stem
    )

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
        final_rgb = procedural_upscale(it, stock_rgba, has_alpha)
        final_hd_path, pbr_paths, metrics = save_texture(
            work_dir, it, stock_im, final_rgb, has_alpha
        )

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


def cmd_sheet(args: argparse.Namespace) -> int:
    work_dir = args.work_dir.resolve()
    manifest, progress = load_state(work_dir)
    item_map = {it["stem"]: it for it in manifest["items"]}
    done = [
        (stem, rec)
        for stem, rec in progress.items()
        if rec.get("status") == "done" and stem in item_map
    ]
    done.sort(key=lambda x: x[1].get("updated_at", ""), reverse=True)
    selected = done[: args.last]
    if not selected:
        print("No completed textures yet.")
        return 0

    tile = 220
    header_h = 30
    rows: list[Image.Image] = []
    for stem, rec in selected:
        it = item_map[stem]
        s_im = Image.open(it["stock_path"]).convert("RGB")
        f_im = Image.open(rec["final_hd"]).convert("RGB")
        n_path = work_dir / "pbr" / f"{stem}_n.jpg"
        n_im = Image.open(n_path).convert("RGB") if n_path.is_file() else Image.new("RGB", (tile, tile), (128, 128, 255))

        # 2.5x center close-up crop
        fw, fh = f_im.size
        cw, ch = max(32, int(fw * 0.4)), max(32, int(fh * 0.4))
        cx, cy = (fw - cw) // 2, (fh - ch) // 2
        crop_s = s_im.resize((fw, fh), Image.Resampling.BILINEAR).crop((cx, cy, cx + cw, cy + ch))
        crop_f = f_im.crop((cx, cy, cx + cw, cy + ch))

        panels = [
            ("Stock", s_im.resize((tile, tile), Image.Resampling.BILINEAR)),
            ("Final HD", f_im.resize((tile, tile), Image.Resampling.LANCZOS)),
            ("Crop Stock", crop_s.resize((tile, tile), Image.Resampling.NEAREST)),
            ("Crop HD", crop_f.resize((tile, tile), Image.Resampling.LANCZOS)),
            ("Normal (_n)", n_im.resize((tile, tile), Image.Resampling.LANCZOS)),
        ]
        row = Image.new("RGB", (tile * len(panels), tile + header_h), (20, 22, 26))
        draw = ImageDraw.Draw(row)
        m = rec.get("metrics", {})
        draw.text(
            (6, 3),
            f"T{it['tier']} {stem} ({it['stock_size'][0]}x{it['stock_size'][1]}->{it['target_size'][0]}x{it['target_size'][1]}) "
            f"| MAE={m.get('rgb_mae',0):.2f} Luma={m.get('luma_shift',0):.2f} HF={m.get('hf_ratio',0):.2f}x",
            fill=(235, 220, 170),
        )
        for i, (lbl, pim) in enumerate(panels):
            row.paste(pim, (i * tile, header_h))
            draw.text((i * tile + 6, 16), lbl, fill=(175, 190, 205))
        rows.append(row)

    out_path = args.out or (work_dir / "sheets" / f"review_latest_{len(rows)}.png")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    sheet = Image.new("RGB", (rows[0].width, sum(r.height for r in rows)), (16, 18, 22))
    y = 0
    for r in rows:
        sheet.paste(r, (0, y))
        y += r.height
    sheet.save(out_path)
    print(f"Wrote review sheet: {out_path} ({len(rows)} rows)")
    return 0


def cmd_pack(args: argparse.Namespace) -> int:
    work_dir = args.work_dir.resolve()
    manifest, progress = load_state(work_dir)
    staging_hd = work_dir / "_stage_hd"
    staging_pbr = work_dir / "_stage_pbr"
    if staging_hd.exists():
        shutil.rmtree(staging_hd)
    if staging_pbr.exists():
        shutil.rmtree(staging_pbr)
    staging_hd.mkdir(parents=True)
    staging_pbr.mkdir(parents=True)

    def clear_stem_variants(root: Path, rel_no_ext: str | Path) -> None:
        base = root / rel_no_ext
        for ext in (".jpg", ".jpeg", ".png", ".tga", ".webp"):
            old = base.with_name(f"{base.name}{ext}")
            if old.is_file():
                old.unlink()

    # Layer 1 (lowest priority): optional baseline HD pk3 (for skipped FX/HUD & not-yet-rebuilt items)
    baseline_pk3 = args.baseline_hd_pk3 or (
        Path(manifest["meta"]["baseline_hd_pk3"]) if manifest["meta"].get("baseline_hd_pk3") else None
    )
    if baseline_pk3 and baseline_pk3.is_file() and not args.rebuilt_only:
        with zipfile.ZipFile(baseline_pk3) as zf:
            all_stems = {amc.stem_of(n) for n in zf.namelist() if not n.endswith("/")}
            for name in zf.namelist():
                if name.endswith("/"):
                    continue
                st = amc.stem_of(name)
                is_pbr_entry = (
                    (st.endswith("_n") and st[:-2] in all_stems)
                    or (st.endswith("_orm") and st[:-4] in all_stems)
                    or (st.endswith("_h") and st[:-2] in all_stems)
                )
                dst_root = staging_pbr if is_pbr_entry else staging_hd
                dst = dst_root / name
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_bytes(zf.read(name))

    # Layer 2: optional CC0 HD & PBR dirs (takes priority over baseline)
    if args.cc0_hd_dir and args.cc0_hd_dir.is_dir():
        for fp in args.cc0_hd_dir.rglob("*"):
            if fp.is_file():
                rel = fp.relative_to(args.cc0_hd_dir)
                clear_stem_variants(staging_hd, rel.with_suffix(""))
                dst = staging_hd / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(fp, dst)
    if args.cc0_pbr_dir and args.cc0_pbr_dir.is_dir():
        for fp in args.cc0_pbr_dir.rglob("*"):
            if fp.is_file():
                rel = fp.relative_to(args.cc0_pbr_dir)
                clear_stem_variants(staging_pbr, rel.with_suffix(""))
                dst = staging_pbr / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(fp, dst)

    # Layer 3 (highest priority): newly rebuilt AI+OKLab-locked textures & PBR sidecars
    rebuilt_count = 0
    for stem, rec in progress.items():
        if rec.get("status") not in ("done", "done_procedural"):
            # Preserve any existing PBR sidecars on disk for upgraded items awaiting 2K AI re-run
            for sfx in ("_n.jpg", "_orm.jpg", "_h.jpg", "_n.png", "_orm.png"):
                pf = work_dir / "pbr" / f"{stem}{sfx}"
                if pf.is_file():
                    rel = pf.relative_to(work_dir / "pbr")
                    dst = staging_pbr / rel
                    if not any(
                        (staging_pbr / rel.with_suffix(e)).is_file()
                        for e in (".jpg", ".jpeg", ".png", ".tga", ".webp")
                    ):
                        dst.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copy2(pf, dst)
            continue
        f_hd = Path(rec["final_hd"])
        if f_hd.is_file():
            clear_stem_variants(staging_hd, stem)
            dst = staging_hd / f"{stem}{f_hd.suffix.lower()}"
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(f_hd, dst)
            rebuilt_count += 1
        for p_str in rec.get("pbr", []):
            pf = Path(p_str)
            if pf.is_file():
                rel = pf.relative_to(work_dir / "pbr")
                clear_stem_variants(staging_pbr, rel.with_suffix(""))
                dst = staging_pbr / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(pf, dst)

    if args.out_hd_pk3:
        n = pipe.pack_deterministic_pk3(staging_hd, args.out_hd_pk3)
        print(f"Packed HD pk3: {args.out_hd_pk3} ({n} files, {rebuilt_count} newly rebuilt)")
    if args.out_pbr_pk3:
        n = pipe.pack_deterministic_pk3(staging_pbr, args.out_pbr_pk3)
        print(f"Packed PBR pk3: {args.out_pbr_pk3} ({n} files)")
    if args.out_unified_pk3:
        staging_uni = work_dir / "_stage_unified"
        if staging_uni.exists():
            shutil.rmtree(staging_uni)
        shutil.copytree(staging_hd, staging_uni)
        diffuse_stems = {
            str(fp.relative_to(staging_uni).with_suffix("")).lower()
            for fp in staging_uni.rglob("*")
            if fp.is_file()
        }
        pbr_added = 0
        for fp in sorted(staging_pbr.rglob("*")):
            if not fp.is_file():
                continue
            rel = fp.relative_to(staging_pbr)
            if str(rel.with_suffix("")).lower() in diffuse_stems:
                continue
            dst = staging_uni / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(fp, dst)
            pbr_added += 1
        n = pipe.pack_deterministic_pk3(staging_uni, args.out_unified_pk3)
        shutil.rmtree(staging_uni)
        print(
            f"Packed unified HD+PBR pk3: {args.out_unified_pk3} "
            f"({n} files, {rebuilt_count} rebuilt diffuse, {pbr_added} PBR sidecars)"
        )

    if args.out_unified_webp_pk3:
        from concurrent.futures import ThreadPoolExecutor

        staging_webp = work_dir / "_stage_unified_webp"
        if staging_webp.exists():
            shutil.rmtree(staging_webp)
        staging_webp.mkdir(parents=True)

        diffuse_stems = {
            str(fp.relative_to(staging_hd).with_suffix("")).lower()
            for fp in staging_hd.rglob("*")
            if fp.is_file()
        }
        jobs: list[tuple[Path, Path, str]] = []
        for fp in sorted(staging_hd.rglob("*")):
            if not fp.is_file():
                continue
            rel = fp.relative_to(staging_hd)
            jobs.append((fp, staging_webp / rel.with_suffix(".webp"), "diffuse"))
        for fp in sorted(staging_pbr.rglob("*")):
            if not fp.is_file():
                continue
            rel = fp.relative_to(staging_pbr)
            stem_low = str(rel.with_suffix("")).lower()
            if stem_low in diffuse_stems:
                continue
            kind = "orm" if stem_low.endswith("_orm") else ("height" if stem_low.endswith("_h") else "normal")
            jobs.append((fp, staging_webp / rel.with_suffix(".webp"), kind))

        def encode_one(job: tuple[Path, Path, str]) -> int:
            src, dst, kind = job
            dst.parent.mkdir(parents=True, exist_ok=True)
            if src.suffix.lower() == ".webp":
                shutil.copy2(src, dst)
                return 1
            try:
                im = Image.open(src)
                has_a = "A" in im.getbands() and (np.asarray(im.getchannel("A")) < 254).any()
                if kind == "orm":
                    im = im.convert("RGB")
                    if args.orm_half_res and min(im.size) >= 128:
                        im = im.resize((max(1, im.width // 2), max(1, im.height // 2)), Image.Resampling.LANCZOS)
                    im.save(dst, "WEBP", quality=args.pbr_webp_quality, method=4)
                elif kind == "normal":
                    im.convert("RGB").save(dst, "WEBP", quality=min(95, args.pbr_webp_quality + 4), method=4)
                elif kind == "height":
                    im.convert("L").save(dst, "WEBP", quality=args.pbr_webp_quality, method=4)
                else:
                    out_im = im.convert("RGBA") if has_a else im.convert("RGB")
                    out_im.save(dst, "WEBP", quality=args.webp_quality, method=4)
                return 1
            except Exception as exc:
                print(f"WARN: failed WebP encode for {src}: {exc}", file=sys.stderr)
                return 0

        with ThreadPoolExecutor(max_workers=min(12, max(2, os.cpu_count() or 4))) as pool:
            encoded = sum(pool.map(encode_one, jobs))
        n = pipe.pack_deterministic_pk3(staging_webp, args.out_unified_webp_pk3)
        shutil.rmtree(staging_webp)
        print(
            f"Packed unified WebP HD+PBR pk3: {args.out_unified_webp_pk3} "
            f"({n} files, {encoded} encoded, {rebuilt_count} rebuilt diffuse)"
        )

    shutil.rmtree(staging_hd)
    shutil.rmtree(staging_pbr)
    return 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_init = sub.add_parser("init", help="Build prioritized manifest and pre-AI conditioned inputs.")
    p_init.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_init.add_argument("--pak0", type=Path, default=Path.home() / "etlegacy/etmain/pak0.pk3")
    p_init.add_argument("--baseline-hd-pk3", type=Path, default=None)
    p_init.add_argument("--max-dim", type=int, default=1024)
    p_init.add_argument("--overwrite-pre-ai", action="store_true")

    p_uh = sub.add_parser(
        "upgrade-hero",
        help="Upgrade hero 2K atlases (overlapping subtiles) & rescue skipped 3D textures in place.",
    )
    p_uh.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_uh.add_argument("--pak0", type=Path, default=None)

    p_st = sub.add_parser("status", help="Refresh and print PROGRESS.md.")
    p_st.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))

    p_nx = sub.add_parser("next", help="Claim next N pending textures as JSON.")
    p_nx.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_nx.add_argument("--count", type=int, default=6)
    p_nx.add_argument("--tier", type=int, default=0, choices=(0, 1, 2, 3))
    p_nx.add_argument("--reclaim", action="store_true", help="Reset stale in_progress items back to pending.")
    p_nx.add_argument("--retry-failed", action="store_true")

    p_fin = sub.add_parser("finalize", help="Post-process and record a completed AI remaster.")
    p_fin.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_fin.add_argument("--stem", type=str, required=True)
    p_fin.add_argument("--ai-raw", type=Path, default=None)
    p_fin.add_argument("--ai-tiles", type=str, default=None, help="JSON file or 'id=path,id=path' for sub-tiles")

    p_fail = sub.add_parser("fail", help="Record a failed item for later retry (or content_filtered).")
    p_fail.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_fail.add_argument("--stem", type=str, required=True)
    p_fail.add_argument("--reason", type=str, required=True)
    p_fail.add_argument("--permanent", action="store_true", help="Mark as content_filtered so --retry-failed skips it.")

    p_fb = sub.add_parser(
        "fallback-procedural",
        help="Generate crisp non-AI Catmull-Rom + CAS + PBR upgrades for content_filtered items.",
    )
    p_fb.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_fb.add_argument("--overwrite", action="store_true")

    p_sh = sub.add_parser("sheet", help="Render a visual A/B review contact sheet of latest completed textures.")
    p_sh.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_sh.add_argument("--last", type=int, default=12)
    p_sh.add_argument("--out", type=Path, default=None)

    p_pk = sub.add_parser("pack", help="Assemble deterministic HD & PBR .pk3 archives.")
    p_pk.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    p_pk.add_argument("--baseline-hd-pk3", type=Path, default=None)
    p_pk.add_argument("--cc0-hd-dir", type=Path, default=None)
    p_pk.add_argument("--cc0-pbr-dir", type=Path, default=None)
    p_pk.add_argument("--out-hd-pk3", type=Path, default=None)
    p_pk.add_argument("--out-pbr-pk3", type=Path, default=None)
    p_pk.add_argument("--out-unified-pk3", type=Path, default=None)
    p_pk.add_argument("--out-unified-webp-pk3", type=Path, default=None)
    p_pk.add_argument("--webp-quality", type=int, default=88)
    p_pk.add_argument("--pbr-webp-quality", type=int, default=86)
    p_pk.add_argument("--orm-half-res", action="store_true", default=True)
    p_pk.add_argument("--rebuilt-only", action="store_true")

    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.cmd == "init":
        return cmd_init(args)
    if args.cmd == "upgrade-hero":
        return cmd_upgrade_hero(args)
    if args.cmd == "status":
        return cmd_status(args)
    if args.cmd == "next":
        return cmd_next(args)
    if args.cmd == "finalize":
        return cmd_finalize(args)
    if args.cmd == "fail":
        return cmd_fail(args)
    if args.cmd == "fallback-procedural":
        return cmd_fallback_procedural(args)
    if args.cmd == "sheet":
        return cmd_sheet(args)
    if args.cmd == "pack":
        return cmd_pack(args)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
