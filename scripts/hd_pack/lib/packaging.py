"""Review contact-sheet generation (`sheet`) and deterministic `.pk3` assembly (`pack`)."""

from __future__ import annotations

import argparse
import os
import shutil
import sys
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

import audit_map_coverage as amc
import build_hd_pbr_pack as pipe
from .state import load_state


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
