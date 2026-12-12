"""Pak0 scanning, manifest item construction, and `init` / `upgrade-hero` subcommands."""

from __future__ import annotations

import argparse
import io
import json
import sys
import zipfile
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

import audit_map_coverage as amc
import build_hd_pbr_pack as pipe
from .imaging import pre_condition_stock, prepare_subtile_pre_ai_images
from .rules import (
    IMAGE_EXTS,
    STOCK_MAPS,
    build_remaster_prompt,
    compute_subtile_boxes,
    is_hero_2k_atlas,
    is_skipped_stem,
    is_tiling_texture,
)
from .state import atomic_write_json, load_state, state_lock, utc_now, write_progress_markdown


def parse_shader_map_refs(zp: zipfile.ZipFile) -> dict[str, set[str]]:
    return amc.parse_shader_map_refs(zp)


def scan_stock_map_usage(
    zp: zipfile.ZipFile,
    pak_imgs: dict[str, str],
    cc0_stems: set[str],
) -> dict[str, list[str]]:
    low = {n.lower(): n for n in zp.namelist()}
    shader_to_tex = parse_shader_map_refs(zp)
    map_usage: dict[str, list[str]] = {}
    for mname in STOCK_MAPS:
        bsp_ent = low.get(f"maps/{mname}.bsp")
        if not bsp_ent:
            continue
        shs, mds, skins = amc.parse_bsp_references(zp.read(bsp_ent))
        script_ent = low.get(f"maps/{mname}.script")
        if script_ent:
            sc_mds, sc_skins = amc.parse_script_references(
                zp.read(script_ent).decode("latin1", errors="ignore")
            )
            mds |= sc_mds
            skins |= sc_skins
        for mp in mds:
            if mp in low:
                shs |= amc.parse_md3_or_mdc_shaders(zp.read(low[mp]))
        for sp in skins:
            if sp in low:
                shs |= amc.parse_skin_shaders(zp.read(low[sp]).decode("latin1", errors="ignore"))
        expanded: set[str] = set()
        for s in shs:
            expanded.add(s)
            expanded |= shader_to_tex.get(s, set())
        for t in expanded:
            if t in pak_imgs and t not in cc0_stems:
                map_usage.setdefault(t, []).append(mname)
    return map_usage


def build_manifest_item(
    work_dir: Path,
    stem: str,
    pak_entry: str,
    raw_bytes: bytes,
    tier: int,
    maps: list[str],
    max_dim: int,
    overwrite_pre_ai: bool = False,
) -> dict[str, Any] | None:
    stock_dir = work_dir / "stock"
    pre_ai_dir = work_dir / "pre_ai"
    is_jpeg = pak_entry.lower().endswith((".jpg", ".jpeg"))
    try:
        im = Image.open(io.BytesIO(raw_bytes)).convert("RGBA")
    except Exception as exc:
        print(f"WARN: skipping unreadable {pak_entry}: {exc}", file=sys.stderr)
        return None

    sw, sh = im.size
    stock_rgba = np.asarray(im, dtype=np.uint8)
    has_alpha = bool((stock_rgba[..., 3] < 250).any() and (stock_rgba[..., 3] > 12).any())
    tiling = is_tiling_texture(stem, has_alpha)
    hero_2k = is_hero_2k_atlas(stem, sw, sh)
    item_max_dim = max(max_dim, 2048) if hero_2k else max_dim

    # Preserve exact stock aspect ratio up to item_max_dim (avoid blowing up <=16px strips/cubemaps).
    if max(sw, sh) <= 16:
        eff_scale = min(4.0, item_max_dim / max(1, max(sw, sh)))
    else:
        eff_scale = item_max_dim / max(1, max(sw, sh))
    tw = pipe.nearest_pot(int(round(sw * eff_scale)), item_max_dim)
    th = pipe.nearest_pot(int(round(sh * eff_scale)), item_max_dim)
    profile, pbr_eligible = pipe.classify_texture(stem)

    # Save lossless stock PNG for deterministic reference
    stock_out = stock_dir / f"{stem}.png"
    if not stock_out.is_file():
        stock_out.parent.mkdir(parents=True, exist_ok=True)
        im.save(stock_out, compress_level=4)

    subtile_boxes = compute_subtile_boxes(tw, th, is_hero=hero_2k, is_tiling=tiling)
    subtiles: list[dict[str, Any]] = []
    if subtile_boxes:
        subtiles = prepare_subtile_pre_ai_images(
            stock_rgba=stock_rgba,
            is_jpeg=is_jpeg,
            has_alpha=has_alpha,
            tw=tw,
            th=th,
            subtile_boxes=subtile_boxes,
            out_dir=pre_ai_dir,
            stem=stem,
            overwrite=overwrite_pre_ai,
        )
        for st in subtiles:
            st["prompt"] = build_remaster_prompt(
                stem, profile, (1, 1), has_alpha, tiling, subtile_id=st["id"]
            )

    pre_out = pre_ai_dir / f"{stem}.png"
    pre_sq, tile_pack, wrap_pad = pre_condition_stock(
        stock_rgba=stock_rgba,
        is_jpeg=is_jpeg,
        has_alpha=has_alpha,
        is_tiling=tiling,
    )
    if not pre_out.is_file() or overwrite_pre_ai:
        pre_out.parent.mkdir(parents=True, exist_ok=True)
        Image.fromarray(pre_sq, "RGB").save(pre_out, compress_level=4)

    prompt = build_remaster_prompt(stem, profile, (1, 1) if subtiles else tile_pack, has_alpha, tiling)
    rec: dict[str, Any] = {
        "stem": stem,
        "pak0_entry": pak_entry,
        "tier": tier,
        "maps": sorted(set(maps)),
        "stock_size": [sw, sh],
        "target_size": [tw, th],
        "pre_ai_size": [int(pre_sq.shape[1]), int(pre_sq.shape[0])],
        "tile_pack": [1, 1] if subtiles else [int(tile_pack[0]), int(tile_pack[1])],
        "wrap_pad_px": 0 if subtiles else int(wrap_pad),
        "is_jpeg": is_jpeg,
        "has_alpha": has_alpha,
        "is_tiling": tiling,
        "is_hero_2k": hero_2k,
        "material_class": profile.name,
        "pbr_eligible": pbr_eligible,
        "stock_path": str(stock_out),
        "pre_ai_path": str(pre_out),
        "prompt": prompt,
    }
    if subtiles:
        rec["subtiles"] = subtiles
    return rec


def cmd_init(args: argparse.Namespace) -> int:
    work_dir: Path = args.work_dir.resolve()
    pak0: Path = args.pak0.expanduser().resolve()
    if not pak0.is_file():
        sys.exit(f"ERROR: pak0 not found: {pak0}")

    cc0_map_path = Path(__file__).resolve().parent.parent / "stock_maps_cc0_map.json"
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
        pak_imgs = {
            amc.stem_of(n): n
            for n in zp.namelist()
            if n.lower().endswith(IMAGE_EXTS)
        }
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
        pak_imgs = {
            amc.stem_of(n): n
            for n in zp.namelist()
            if n.lower().endswith(IMAGE_EXTS)
        }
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
