#!/usr/bin/env python3
"""Parallel resumable Codex CLI (`gpt-image-2`) worker for ETGold's HD texture rebuild queue.

Claims pending/failed textures from `rebuild_queue.py` (fcntl.flock-safe), runs `codex exec`
with built-in `image_generation` on each palette-locked pre-AI input, and finalizes every
completed texture (unpad, unpack aspect grid, OKLab frequency-separation color lock, alpha
pinning, and paired PBR sidecars) into `/mnt/Rusty/etgold_hd_rebuild`.

Usage:
  # Quick 2-texture smoke test:
  python3 scripts/hd_pack/run_codex_worker.py --work-dir /mnt/Rusty/etgold_hd_rebuild --tier 2 --workers 2 --limit 2 --retry-failed

  # Full Tier 2 run with 4 parallel Codex workers:
  python3 scripts/hd_pack/run_codex_worker.py --work-dir /mnt/Rusty/etgold_hd_rebuild --tier 2 --workers 4 --retry-failed --reclaim

  # Drain all remaining tiers (Tier 2 -> Tier 3) automatically:
  python3 scripts/hd_pack/run_codex_worker.py --work-dir /mnt/Rusty/etgold_hd_rebuild --tier 0 --workers 4 --retry-failed --reclaim
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

QUEUE_SCRIPT = Path(__file__).resolve().parent / "rebuild_queue.py"
GEN_IMG_RE = re.compile(r"(/[^\s\"']+generated_images/[^\s\"']+\.(?:png|jpg|jpeg|webp))", re.IGNORECASE)
OUT_PATH_RE = re.compile(r"([^\s\"']+\.(?:png|jpg|jpeg|webp))", re.IGNORECASE)

QUOTA_PATTERNS = (
    "429",
    "rate_limit",
    "rate limit",
    "quota",
    "usage limit",
    "usage_limit",
    "too many requests",
    "exhausted",
    "insufficient_quota",
)
POLICY_PATTERNS = (
    "content_policy",
    "content policy",
    "safety system",
    "moderation",
    "safety filter",
    "policy violation",
    "cannot generate",
    "can't generate",
    "unable to generate",
    "refused",
)


def run_queue_cmd(args_list: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(QUEUE_SCRIPT), *args_list],
        capture_output=True,
        text=True,
        check=False,
    )


def claim_one(work_dir: Path, tier: int, retry_failed: bool, reclaim: bool) -> dict[str, Any] | None:
    cmd = ["next", "--work-dir", str(work_dir), "--count", "1"]
    if tier in (1, 2, 3):
        cmd += ["--tier", str(tier)]
    if retry_failed:
        cmd.append("--retry-failed")
    if reclaim:
        cmd.append("--reclaim")
    res = run_queue_cmd(cmd)
    if res.returncode != 0:
        print(f"ERROR claiming next item: {res.stderr.strip()}", file=sys.stderr, flush=True)
        return None
    items = json.loads(res.stdout)
    return items[0] if items else None


def build_codex_prompt(item: dict[str, Any], subtile: dict[str, Any] | None = None) -> str:
    base_prompt = (subtile.get("prompt") if subtile else None) or item.get("prompt") or ""
    if base_prompt:
        return (
            "Upscale and enhance the surface detail of the attached low-resolution PBR diffuse albedo UV sheet "
            "using your built-in `image_generation` tool in ONE single 1024x1024 square call. Do NOT inspect "
            "repository files, do NOT run imagemagick/resize, and do NOT do multi-pass retries. Immediately copy "
            "the generated image to `./out.png` (or print its full path) and finish.\n\n"
            f"PROMPT REQUIREMENTS:\n{base_prompt}"
        )

    nx, ny = item["tile_pack"]
    has_alpha = bool(item["has_alpha"])
    is_tiling = bool(item["is_tiling"])
    mat_class = item["material_class"]

    layout_rule = (
        f"The attached image is a {nx}x{ny} repeated grid of the exact same texture strip/panel; "
        f"preserve ALL {nx}x{ny} repeated tiles in exact grid alignment edge-to-edge."
        if (nx > 1 or ny > 1)
        else "Keep the EXACT 1:1 orthographic flat UV layout, proportions, and pixel alignment of every feature edge-to-edge."
    )
    tiling_rule = (
        "Seamless edge-to-edge tiling surface with zero borders or seams."
        if is_tiling
        else "Flat orthographic UV texture filling the entire square with no borders or margins."
    )
    alpha_rule = (
        " Keep crisp cutout silhouettes and solid consistent background fill matching the input (alpha-masked in-game)."
        if has_alpha
        else ""
    )

    return (
        f"Upscale and enhance the surface detail of the attached low-resolution PBR diffuse albedo texture "
        f"(material class: `{mat_class}`) using your built-in `image_generation` tool in ONE single 1024x1024 "
        f"square call. Do NOT inspect repository files, do NOT run imagemagick/resize, and do NOT do multi-pass "
        f"retries. Immediately copy the generated image to `./out.png` (or print its full path) and finish.\n\n"
        f"STRICT RULES:\n"
        f"- {layout_rule} {tiling_rule}{alpha_rule}\n"
        f"- Preserve the EXACT original color palette, value/darkness, hue, and exact scuff/seam/stain locations. "
        f"Do NOT brighten or darken, do NOT shift hue, do NOT add spotlights, vignettes, or cast shadows.\n"
        f"- Synthesize sharp, modern photorealistic physical surface micro-detail (grain, pores, fibers, "
        f"weathered metal scratches, rust flecks, rivets, mortar grit) matching the original features."
    )


def find_generated_image(tmp_dir: Path, stdout: str, stderr: str, last_msg: str) -> Path | None:
    for candidate in (tmp_dir / "out.png", tmp_dir / "out.jpg", tmp_dir / "out.jpeg"):
        if candidate.is_file() and candidate.stat().st_size > 1000:
            return candidate
    for p in sorted(tmp_dir.iterdir()):
        if p.is_file() and p.suffix.lower() in (".png", ".jpg", ".jpeg", ".webp") and p.stat().st_size > 1000:
            return p
    combined = "\n".join((last_msg, stdout, stderr))
    for rx in (GEN_IMG_RE, OUT_PATH_RE):
        for m in reversed(list(rx.finditer(combined))):
            raw = m.group(1).strip("`'\"()[].,;")
            p = Path(raw)
            if not p.is_absolute():
                p = tmp_dir / p
            if p.is_file() and p.stat().st_size > 1000 and "pre_ai" not in str(p):
                return p
    return None


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--work-dir", type=Path, default=Path("/mnt/Rusty/etgold_hd_rebuild"))
    ap.add_argument("--tier", type=int, default=2, choices=(0, 1, 2, 3), help="0 = all tiers in order")
    ap.add_argument("--workers", type=int, default=4, help="Parallel codex exec workers (default: 4)")
    ap.add_argument("--limit", type=int, default=0, help="Max textures to attempt this run (0 = unlimited)")
    ap.add_argument("--retry-failed", action="store_true", help="Also claim previously failed (503/429) items")
    ap.add_argument("--reclaim", action="store_true", help="Reclaim stale in_progress items once at startup")
    ap.add_argument("--reasoning", type=str, default="low", choices=("low", "medium", "high"))
    ap.add_argument("--timeout", type=int, default=180, help="Per-texture codex exec timeout seconds")
    ap.add_argument("--sheet-every", type=int, default=20, help="Render review sheet every N completions")
    args = ap.parse_args(argv)

    work_dir = args.work_dir.resolve()
    codex_exe = shutil.which("codex")
    if not codex_exe:
        sys.exit("ERROR: `codex` CLI not found on PATH.")

    tmp_root = work_dir / "_codex_tmp"
    tmp_root.mkdir(parents=True, exist_ok=True)

    if args.reclaim:
        # Run a quick reclaim via next --count 0? next requires count>=1, so reset via lock directly
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import rebuild_queue as rq

        with rq.state_lock(work_dir):
            manifest, progress = rq.load_state(work_dir)
            reclaimed = 0
            for stem, rec in progress.items():
                if rec.get("status") == "in_progress":
                    rec["status"] = "pending"
                    rec["updated_at"] = rq.utc_now()
                    reclaimed += 1
            if reclaimed:
                rq.atomic_write_json(work_dir / "progress.json", progress)
                rq.write_progress_markdown(work_dir, manifest, progress)
                print(f"Reclaimed {reclaimed} stale in_progress item(s).", flush=True)

    lock = threading.Lock()
    stop_event = threading.Event()
    stats = {"claimed": 0, "done": 0, "failed": 0, "filtered": 0, "quota_stop": False}

    def worker_loop(wid: int) -> None:
        while not stop_event.is_set():
            with lock:
                if args.limit > 0 and stats["claimed"] >= args.limit:
                    return
                item = claim_one(work_dir, args.tier, args.retry_failed, reclaim=False)
                if item is None:
                    return
                stats["claimed"] += 1
                seq = stats["claimed"]

            stem = item["stem"]
            safe = stem.replace("/", "__")
            item_tmp = tmp_root / f"w{wid}_{seq}_{safe}"
            if item_tmp.exists():
                shutil.rmtree(item_tmp, ignore_errors=True)
            item_tmp.mkdir(parents=True, exist_ok=True)
            def run_single_codex(in_image: str, prompt_text: str, run_dir: Path) -> tuple[Path | None, str, str, int]:
                run_dir.mkdir(parents=True, exist_ok=True)
                lm_path = run_dir / "last_msg.txt"
                cmd = [
                    codex_exe,
                    "exec",
                    "-i",
                    in_image,
                    "-s",
                    "workspace-write",
                    "-C",
                    str(run_dir),
                    "-c",
                    f'model_reasoning_effort="{args.reasoning}"',
                    "--skip-git-repo-check",
                    "--ephemeral",
                    "-o",
                    str(lm_path),
                    prompt_text,
                ]
                proc = subprocess.run(
                    cmd,
                    capture_output=True,
                    text=True,
                    timeout=args.timeout,
                    check=False,
                )
                last_msg = lm_path.read_text(encoding="utf-8", errors="ignore") if lm_path.is_file() else ""
                img = find_generated_image(run_dir, proc.stdout, proc.stderr, last_msg)
                blob = f"{last_msg}\n{proc.stdout}\n{proc.stderr}"
                snippet = (last_msg.strip() or proc.stderr.strip() or proc.stdout.strip())[-160:].replace("\n", " ")
                return img, blob, snippet, proc.returncode

            t0 = time.monotonic()
            subtiles = item.get("subtiles") or []
            try:
                fin: subprocess.CompletedProcess[str] | None = None
                err_blob = ""
                err_snippet = ""
                err_rc = 0
                ok_generated = False

                if subtiles:
                    tile_outputs: dict[str, str] = {}
                    all_tiles_ok = True
                    for st in subtiles:
                        tid = st["id"]
                        # Reuse already-saved sub-tile if a previous run partially completed
                        cached = None
                        for ext in (".png", ".jpg", ".jpeg", ".webp"):
                            cand = work_dir / "ai_raw" / f"{stem}__tile_{tid}{ext}"
                            if cand.is_file() and cand.stat().st_size > 1000:
                                cached = cand
                                break
                        if cached is not None:
                            tile_outputs[tid] = str(cached)
                            continue
                        t_img, err_blob, err_snippet, err_rc = run_single_codex(
                            st["pre_ai_path"],
                            build_codex_prompt(item, subtile=st),
                            item_tmp / f"tile_{tid}",
                        )
                        if t_img is None:
                            all_tiles_ok = False
                            break
                        dst_tile = work_dir / "ai_raw" / f"{stem}__tile_{tid}{t_img.suffix.lower()}"
                        dst_tile.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copy2(t_img, dst_tile)
                        tile_outputs[tid] = str(dst_tile)
                    if all_tiles_ok:
                        ok_generated = True
                        tiles_json = item_tmp / "tiles.json"
                        tiles_json.write_text(json.dumps(tile_outputs, indent=2), encoding="utf-8")
                        fin = run_queue_cmd(
                            [
                                "finalize",
                                "--work-dir",
                                str(work_dir),
                                "--stem",
                                stem,
                                "--ai-tiles",
                                str(tiles_json),
                            ]
                        )
                else:
                    img_path, err_blob, err_snippet, err_rc = run_single_codex(
                        item["pre_ai_path"],
                        build_codex_prompt(item),
                        item_tmp,
                    )
                    if img_path is not None:
                        ok_generated = True
                        fin = run_queue_cmd(
                            [
                                "finalize",
                                "--work-dir",
                                str(work_dir),
                                "--stem",
                                stem,
                                "--ai-raw",
                                str(img_path),
                            ]
                        )

                elapsed = time.monotonic() - t0
                if ok_generated and fin is not None:
                    if fin.returncode == 0:
                        with lock:
                            stats["done"] += 1
                            done_n = stats["done"]
                        print(f"[W{wid} #{seq} {elapsed:.0f}s] {fin.stdout.strip()}", flush=True)
                        if args.sheet_every > 0 and done_n % args.sheet_every == 0:
                            sh_out = work_dir / "sheets" / f"codex_batch_{done_n:03d}.png"
                            run_queue_cmd(
                                [
                                    "sheet",
                                    "--work-dir",
                                    str(work_dir),
                                    "--last",
                                    "12",
                                    "--out",
                                    str(sh_out),
                                ]
                            )
                            print(f"  -> saved periodic review sheet: {sh_out}", flush=True)
                    else:
                        run_queue_cmd(
                            [
                                "fail",
                                "--work-dir",
                                str(work_dir),
                                "--stem",
                                stem,
                                "--reason",
                                f"finalize error: {fin.stderr.strip()[:120]}",
                            ]
                        )
                        with lock:
                            stats["failed"] += 1
                        print(f"[W{wid} #{seq}] FINALIZE ERROR {stem}: {fin.stderr.strip()}", file=sys.stderr, flush=True)
                else:
                    blob = err_blob.lower()
                    if any(tok in blob for tok in QUOTA_PATTERNS):
                        run_queue_cmd(
                            [
                                "fail",
                                "--work-dir",
                                str(work_dir),
                                "--stem",
                                stem,
                                "--reason",
                                "Codex 429/quota exhausted",
                            ]
                        )
                        with lock:
                            stats["failed"] += 1
                            stats["quota_stop"] = True
                        stop_event.set()
                        print(f"[W{wid} #{seq} {elapsed:.0f}s] QUOTA HIT on {stem}; stopping workers cleanly.", flush=True)
                    elif any(tok in blob for tok in POLICY_PATTERNS):
                        run_queue_cmd(
                            [
                                "fail",
                                "--work-dir",
                                str(work_dir),
                                "--stem",
                                stem,
                                "--reason",
                                "Codex content/safety filter",
                                "--permanent",
                            ]
                        )
                        with lock:
                            stats["filtered"] += 1
                        print(f"[W{wid} #{seq} {elapsed:.0f}s] CONTENT_FILTERED {stem}", flush=True)
                    else:
                        run_queue_cmd(
                            [
                                "fail",
                                "--work-dir",
                                str(work_dir),
                                "--stem",
                                stem,
                                "--reason",
                                f"codex rc={err_rc}: {err_snippet}",
                            ]
                        )
                        with lock:
                            stats["failed"] += 1
                        print(f"[W{wid} #{seq} {elapsed:.0f}s] FAILED {stem} (rc={err_rc}): {err_snippet}", flush=True)
            except subprocess.TimeoutExpired:
                run_queue_cmd(
                    [
                        "fail",
                        "--work-dir",
                        str(work_dir),
                        "--stem",
                        stem,
                        "--reason",
                        f"codex timeout ({args.timeout}s)",
                    ]
                )
                with lock:
                    stats["failed"] += 1
                print(f"[W{wid} #{seq}] TIMEOUT {stem} ({args.timeout}s)", flush=True)
            finally:
                shutil.rmtree(item_tmp, ignore_errors=True)

    print(
        f"Starting Codex worker pool: workers={args.workers}, tier={args.tier}, "
        f"limit={args.limit or 'all'}, reasoning={args.reasoning}, retry_failed={args.retry_failed}",
        flush=True,
    )
    with ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(worker_loop, i + 1) for i in range(args.workers)]
        for f in futs:
            f.result()

    print(
        f"Codex worker run finished: done={stats['done']}, filtered={stats['filtered']}, "
        f"failed={stats['failed']}, quota_stop={stats['quota_stop']}",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
