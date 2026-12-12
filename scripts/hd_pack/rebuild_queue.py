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
import sys
from pathlib import Path

_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

# Re-export core state & pipeline helpers so callers such as `run_codex_worker.py`
# that `import rebuild_queue as rq` keep working unchanged.
from lib.commands import (  # noqa: E402, F401
    cmd_fail,
    cmd_fallback_procedural,
    cmd_finalize,
    cmd_next,
    cmd_status,
)
from lib.imaging import (  # noqa: E402, F401
    bilateral_2d,
    cas_sharpen_luma,
    catmull_rom_resize,
    deblock_jpeg_8x8,
    dilate_rgb_into_transparent,
    hf_laplacian_std,
    pre_condition_stock,
    prepare_subtile_pre_ai_images,
    stitch_ai_subtiles,
    transparent_rgb_has_content,
)
from lib.packaging import cmd_pack, cmd_sheet  # noqa: E402, F401
from lib.pbr import generate_pbr_sidecars_clean  # noqa: E402, F401
from lib.rules import (  # noqa: E402, F401
    FOLIAGE_MAPOBJECT_TOKENS,
    HERO_ATLAS_PROMPT_HINTS,
    HERO_SUBTILE_HINTS,
    IMAGE_EXTS,
    NEVER_SKIP_PREFIXES,
    NON_TILING_HINTS,
    SKIP_SUBSTRS,
    STOCK_MAPS,
    build_remaster_prompt,
    compute_subtile_boxes,
    compute_tile_pack,
    is_hero_2k_atlas,
    is_skipped_stem,
    is_tiling_texture,
)
from lib.scanner import (  # noqa: E402, F401
    build_manifest_item,
    cmd_init,
    cmd_upgrade_hero,
    parse_shader_map_refs,
    scan_stock_map_usage,
)
from lib.state import (  # noqa: E402, F401
    atomic_write_json,
    atomic_write_text,
    load_state,
    state_lock,
    utc_now,
    write_progress_markdown,
)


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
