"""Flock-safe queue state persistence and PROGRESS.md dashboard rendering."""

from __future__ import annotations

import datetime as dt
import fcntl
import json
import os
from contextlib import contextmanager
from pathlib import Path
from typing import Any


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, path)


def atomic_write_json(path: Path, data: Any) -> None:
    atomic_write_text(path, json.dumps(data, indent=2, sort_keys=False) + "\n")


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


def write_progress_markdown(work_dir: Path, manifest: dict[str, Any], progress: dict[str, Any]) -> None:
    items = manifest["items"]
    counts = {
        1: {"total": 0, "done": 0, "in_progress": 0, "failed": 0},
        2: {"total": 0, "done": 0, "in_progress": 0, "failed": 0},
        3: {"total": 0, "done": 0, "in_progress": 0, "failed": 0},
    }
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
        "# 1. Check status & reclaim any stale in_progress items from a dead session:",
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
