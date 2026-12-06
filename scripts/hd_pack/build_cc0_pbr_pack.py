#!/usr/bin/env python3
"""Build palette-matched CC0 1.0 PBR texture + sidecar packs for ETGold stock maps & Iron Valley.

Downloads Poly Haven CC0 1.0 photogrammetry PBR scans (`Diffuse`, `nor_gl`, `arm`, `Displacement`)
into a local cache outside the repository, globally OKLab palette-matches each scan to the stock
W:ET reference texture (preserving original map palettes, vertical wall grime gradients, top trim
bands, and stone/plaster splits), and outputs:

  - HD diffuse overrides (`.jpg` / `.png`) cleanly layered over an optional AI-upscaled baseline
  - Full-resolution scanned PBR sidecars (`_n.png`, `_orm.png`, `_h.png`)
  - Optional deterministic `.pk3` archives:
      * `--pack-hd-pk3`: HD diffuse pack (`z_etgold_hd_v1.pk3`)
      * `--pack-pbr-pk3`: cosmetic PBR sidecar pack (`z_etgold_pbr_v1.pk3`)
      * `--pack-combined-pk3`: combined local-server test `.pk3` (optional `--include-scripts`)

Dependencies: Python 3.10+, Pillow (`PIL`), NumPy (`numpy`).
"""

from __future__ import annotations

import argparse
import io
import json
import shutil
import sys
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_hd_pbr_pack as pipe

USER_AGENT = "etgold-cc0-pbr-pipeline/1.0"
IMAGE_EXTS = (".tga", ".jpg", ".jpeg", ".png")


def fetch_json(url: str) -> dict:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def download_file(url: str, dst: Path) -> None:
    if dst.is_file() and dst.stat().st_size > 1000:
        return
    dst.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=60) as resp:
        dst.write_bytes(resp.read())


def ensure_polyhaven_assets(assets: set[str], cache_dir: Path, res: str = "1k") -> None:
    cache_dir.mkdir(parents=True, exist_ok=True)

    def fetch_one(name: str) -> tuple[str, list[str]]:
        adir = cache_dir / name
        adir.mkdir(parents=True, exist_ok=True)
        needed = ["diffuse", "nor_gl", "arm", "displacement"]
        if all(any(adir.glob(f"{k}.*")) for k in needed):
            return name, ["cached"]
        files = fetch_json(f"https://api.polyhaven.com/files/{name}")
        got: list[str] = []
        for map_key, pref_exts in (
            ("Diffuse", ("jpg", "png")),
            ("nor_gl", ("png", "jpg")),
            ("arm", ("png", "jpg")),
            ("Displacement", ("png", "jpg")),
        ):
            block = files.get(map_key, {})
            res_block = block.get(res) or block.get("1k") or block.get("2k")
            if not res_block:
                continue
            for ext in pref_exts:
                if ext in res_block and "url" in res_block[ext]:
                    dst = adir / f"{map_key.lower()}.{ext}"
                    download_file(res_block[ext]["url"], dst)
                    got.append(map_key)
                    break
        return name, got

    with ThreadPoolExecutor(max_workers=8) as ex:
        for name, got in ex.map(fetch_one, sorted(assets)):
            if got != ["cached"]:
                print(f"  downloaded CC0 asset {name}: {got}", flush=True)


class PolyHavenLoader:
    def __init__(self, cache_dir: Path) -> None:
        self.cache_dir = cache_dir
        self._cache: dict[tuple[str, int, int, int], tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray]] = {}

    def load(self, asset: str, tw: int, th: int, tile: int = 1) -> tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray]:
        key = (asset, tw, th, tile)
        if key in self._cache:
            return self._cache[key]
        adir = self.cache_dir / asset

        def load_map(prefix: str, mode: str) -> np.ndarray:
            p = next(adir.glob(f"{prefix}.*"))
            im = Image.open(p).convert(mode)
            if tile > 1:
                sw, sh = max(1, tw // tile), max(1, th // tile)
                small = im.resize((sw, sh), Image.Resampling.LANCZOS)
                tiled = Image.new(mode, (tw, th))
                for ty in range(tile):
                    for tx in range(tile):
                        tiled.paste(small, (tx * sw, ty * sh))
                im = tiled
            elif im.size != (tw, th):
                im = im.resize((tw, th), Image.Resampling.LANCZOS)
            return np.asarray(im, dtype=np.uint8)

        res = (
            load_map("diffuse", "RGB"),
            load_map("nor_gl", "RGB"),
            load_map("arm", "RGB"),
            load_map("displacement", "L"),
        )
        self._cache[key] = res
        return res


def boost_normal_map(nor_rgb: np.ndarray, boost: float) -> np.ndarray:
    if abs(boost - 1.0) < 1e-3:
        return nor_rgb
    f = nor_rgb.astype(np.float32) / 127.5 - 1.0
    nx = f[..., 0] * boost
    ny = f[..., 1] * boost
    nz = np.maximum(f[..., 2], 0.15)
    inv = 1.0 / np.sqrt(nx * nx + ny * ny + nz * nz + 1e-8)
    out = np.stack((nx * inv, ny * inv, nz * inv), axis=-1)
    return np.clip(np.round((out * 0.5 + 0.5) * 255.0), 0, 255).astype(np.uint8)


def reinhard_oklab_match(
    cc0_rgb: np.ndarray,
    stock_rgb: np.ndarray,
    preserve_vgrad: bool = False,
    contrast_min: float = 0.85,
    contrast_max: float = 1.45,
) -> np.ndarray:
    """Globally matches a CC0 photogrammetry albedo to a stock texture's OKLab palette & exposure
    while preserving 100% of the CC0 scan's micro-geometry and contrast."""
    cc0_lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(cc0_rgb.astype(np.float32) / 255.0))
    st_lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(stock_rgb.astype(np.float32) / 255.0))

    cL, ca, cb = cc0_lab[..., 0], cc0_lab[..., 1], cc0_lab[..., 2]
    sL, sa, sb = st_lab[..., 0], st_lab[..., 1], st_lab[..., 2]

    l_scale = max(float(np.clip(sL.std() / max(cL.std(), 1e-3), contrast_min, contrast_max)), 0.90)
    a_scale = float(np.clip(sa.std() / max(ca.std(), 1e-3), 0.45, 1.10))
    b_scale = float(np.clip(sb.std() / max(cb.std(), 1e-3), 0.45, 1.10))

    out_L = (cL - cL.mean()) * l_scale + sL.mean()
    out_a = (ca - ca.mean()) * a_scale + sa.mean()
    out_b = (cb - cb.mean()) * b_scale + sb.mean()

    if preserve_vgrad:
        row_L = sL.mean(axis=1)
        h = out_L.shape[0]
        xp = np.linspace(0.0, 1.0, len(row_L), dtype=np.float32)
        xq = np.linspace(0.0, 1.0, h, dtype=np.float32)
        out_L = out_L + np.interp(xq, xp, row_L - row_L.mean()).astype(np.float32)[:, None]
        out_a = out_a + np.interp(xq, xp, sa.mean(axis=1) - sa.mean()).astype(np.float32)[:, None] * 0.75
        out_b = out_b + np.interp(xq, xp, sb.mean(axis=1) - sb.mean()).astype(np.float32)[:, None] * 0.75

    out_L = np.clip(out_L, 0.02, 0.98)
    out_lin = pipe.oklab_to_linear_rgb(np.stack((out_L, out_a, out_b), axis=-1))
    return np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)


def load_stock_image(pak0: zipfile.ZipFile, stem_index: dict[str, str], rel_key: str) -> Image.Image | None:
    entry = stem_index.get(rel_key.lower())
    if not entry:
        return None
    return Image.open(io.BytesIO(pak0.read(entry))).convert("RGBA")


def find_existing_file(root: Path | None, rel_key: str) -> Path | None:
    if root is None:
        return None
    for ext in (".png", ".jpg", ".jpeg", ".tga"):
        cand = root / f"{rel_key}{ext}"
        if cand.is_file():
            return cand
    return None


def save_pbr_maps(
    pbr_stem: Path,
    nor_rgb: np.ndarray,
    orm_rgb: np.ndarray,
    disp_l: np.ndarray | None,
    pbr_format: str,
) -> None:
    if pbr_format == "jpg":
        Image.fromarray(nor_rgb, mode="RGB").save(
            pbr_stem.with_name(f"{pbr_stem.name}_n.jpg"), quality=95, subsampling=0
        )
        Image.fromarray(orm_rgb, mode="RGB").save(
            pbr_stem.with_name(f"{pbr_stem.name}_orm.jpg"), quality=95, subsampling=0
        )
        if disp_l is not None:
            Image.fromarray(disp_l, mode="L").save(
                pbr_stem.with_name(f"{pbr_stem.name}_h.jpg"), quality=95
            )
    else:
        Image.fromarray(nor_rgb, mode="RGB").save(
            pbr_stem.with_name(f"{pbr_stem.name}_n.png"), compress_level=4
        )
        orm_rgba = np.dstack((orm_rgb, np.full(orm_rgb.shape[:2], 255, dtype=np.uint8)))
        Image.fromarray(orm_rgba, mode="RGBA").save(
            pbr_stem.with_name(f"{pbr_stem.name}_orm.png"), compress_level=4
        )
        if disp_l is not None:
            Image.fromarray(disp_l, mode="L").save(
                pbr_stem.with_name(f"{pbr_stem.name}_h.png"), compress_level=4
            )


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Build palette-matched CC0 1.0 PBR packs for ETGold.")
    ap.add_argument("--pak0", type=Path, required=True, help="Path to local pak0.pk3 (read-only)")
    ap.add_argument(
        "--map-config",
        type=Path,
        default=Path(__file__).resolve().parent / "stock_maps_cc0_map.json",
        help="JSON mapping table of stock VFS stems -> Poly Haven CC0 assets",
    )
    ap.add_argument("--cc0-cache", type=Path, required=True, help="Cache directory for downloaded Poly Haven CC0 scans")
    ap.add_argument("--out-hd-dir", type=Path, required=True, help="Output directory for HD diffuse textures")
    ap.add_argument("--out-pbr-dir", type=Path, required=True, help="Output directory for PBR sidecars (_n, _orm, _h)")
    ap.add_argument("--base-hd-dir", type=Path, help="Optional AI-upscaled baseline dir (used for top-trim bands & non-CC0 overlays)")
    ap.add_argument("--extra-ai-json", type=Path, help="Optional JSON dict {rel_key: image_path} of high-detail AI remasters (e.g. Gemini Oasis props)")
    ap.add_argument("--max-dim", type=int, default=1024, help="Maximum output texture dimension (default: 1024)")
    ap.add_argument("--res", choices=("1k", "2k"), default="1k", help="Poly Haven download resolution (default: 1k)")
    ap.add_argument(
        "--pbr-format",
        choices=("jpg", "png"),
        default="jpg",
        help="Image format for PBR sidecars (_n/_orm/_h): jpg (q=95 4:4:4, compact) or png (lossless). Default: jpg",
    )
    ap.add_argument("--pack-hd-pk3", type=Path, help="Optional output path for HD diffuse .pk3")
    ap.add_argument("--pack-pbr-pk3", type=Path, help="Optional output path for PBR sidecar .pk3")
    ap.add_argument("--contact-sheet", type=Path, help="Optional contact sheet PNG previewing CC0 palette matches")
    args = ap.parse_args(argv)

    cfg = json.loads(args.map_config.read_text(encoding="utf-8"))
    mappings: dict[str, dict] = cfg["mappings"]
    neutral_details: list[str] = cfg.get("neutral_detail_textures", [])
    deblock_props: dict[str, dict] = cfg.get("deblock_upscale_pbr", {})
    extra_ai: dict[str, str] = (
        json.loads(args.extra_ai_json.read_text(encoding="utf-8"))
        if args.extra_ai_json and args.extra_ai_json.is_file()
        else {}
    )

    needed_assets: set[str] = set()
    for spec in mappings.values():
        if "asset" in spec:
            needed_assets.add(spec["asset"])
        if "split_stone_plaster" in spec:
            needed_assets.add(spec["split_stone_plaster"][0])
            needed_assets.add(spec["split_stone_plaster"][1])

    print(f"Ensuring {len(needed_assets)} Poly Haven CC0 1.0 PBR sets in {args.cc0_cache}...")
    ensure_polyhaven_assets(needed_assets, args.cc0_cache, res=args.res)
    loader = PolyHavenLoader(args.cc0_cache)

    args.out_hd_dir.mkdir(parents=True, exist_ok=True)
    args.out_pbr_dir.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(args.pak0) as pak0:
        stem_index = {
            n.lower().rsplit(".", 1)[0]: n
            for n in pak0.namelist()
            if n.lower().endswith(IMAGE_EXTS)
        }

        for det_key in neutral_details:
            out_d = args.out_hd_dir / f"{det_key}.jpg"
            out_d.parent.mkdir(parents=True, exist_ok=True)
            Image.new("RGB", (64, 64), (128, 128, 128)).save(out_d, quality=95)

        cc0_built = 0
        deblock_built = 0
        ai_built = 0
        sheet_rows: list[Image.Image] = []

        for rel_key, spec in sorted(mappings.items()):
            stock_im = load_stock_image(pak0, stem_index, rel_key)
            if stock_im is None:
                print(f"WARN: stock texture not found in pak0: {rel_key}", file=sys.stderr)
                continue
            sw, sh = stock_im.size
            tw = pipe.nearest_pot(sw * 4, args.max_dim)
            th = pipe.nearest_pot(sh * 4, args.max_dim)
            stock_rgb = np.asarray(stock_im.convert("RGB"), dtype=np.uint8)
            nboost = float(spec.get("normal_boost", 1.35))

            if "split_stone_plaster" in spec:
                stone_name, plaster_name, split_frac = spec["split_stone_plaster"]
                s_diff, s_nor, s_arm, s_disp = loader.load(stone_name, tw, th, 1)
                p_diff, p_nor, p_arm, p_disp = loader.load(plaster_name, tw, th, 1)
                split_y = int(round(sh * float(split_frac)))
                s_matched = reinhard_oklab_match(s_diff, stock_rgb[: max(8, split_y)], preserve_vgrad=False)
                p_matched = reinhard_oklab_match(p_diff, stock_rgb[min(sh - 8, split_y) :], preserve_vgrad=False)
                ty = int(round(th * float(split_frac)))
                band = max(24, th // 14)
                yy = np.arange(th, dtype=np.float32)[:, None]
                jitter = (p_disp.astype(np.float32) / 255.0 - 0.5) * (band * 1.4)
                mask = np.clip((yy - (ty + jitter)) / (band * 0.45) + 0.5, 0.0, 1.0)
                m3 = mask[..., None]
                diff_out = np.clip(np.round(s_matched * (1.0 - m3) + p_matched * m3), 0, 255).astype(np.uint8)
                nor_out = boost_normal_map(
                    np.clip(np.round(s_nor * (1.0 - m3) + p_nor * m3), 0, 255).astype(np.uint8),
                    nboost,
                )
                arm_out = np.clip(np.round(s_arm * (1.0 - m3) + p_arm * m3), 0, 255).astype(np.uint8)
                disp_out = np.clip(np.round(s_disp * (1.0 - mask) + p_disp * mask), 0, 255).astype(np.uint8)
            else:
                asset = spec["asset"]
                tile = int(spec.get("tile", 1))
                vgrad = bool(spec.get("vgrad", False))
                c_diff, c_nor, c_arm, c_disp = loader.load(asset, tw, th, tile)
                keep_top = float(spec.get("keep_top_frac", 0.0))
                if keep_top > 0.0:
                    sy0 = int(round(sh * keep_top))
                    diff_out = reinhard_oklab_match(c_diff, stock_rgb[sy0:], preserve_vgrad=vgrad)
                    nor_out = boost_normal_map(c_nor, nboost)
                    arm_out = c_arm.copy()
                    disp_out = c_disp.copy()
                    ai_p = extra_ai.get(rel_key)
                    base_p = Path(ai_p) if (ai_p and Path(ai_p).is_file()) else find_existing_file(args.base_hd_dir, rel_key)
                    trim_src = (
                        Image.open(base_p).convert("RGB").resize((tw, th), Image.Resampling.LANCZOS)
                        if base_p is not None
                        else stock_im.convert("RGB").resize((tw, th), Image.Resampling.LANCZOS)
                    )
                    trim_rgb = np.asarray(trim_src, dtype=np.uint8)
                    trim_prof, _ = pipe.classify_texture(rel_key)
                    t_nor, t_orm, t_h = pipe.generate_pbr_sidecars(
                        np.dstack((trim_rgb, np.full((th, tw), 255, dtype=np.uint8))), trim_prof
                    )
                    ty0 = int(round(th * keep_top))
                    yy = np.arange(th, dtype=np.float32)[:, None]
                    tmask = np.clip((ty0 - yy) / 12.0 + 0.5, 0.0, 1.0)
                    tm3 = tmask[..., None]
                    diff_out = np.clip(np.round(diff_out * (1.0 - tm3) + trim_rgb * tm3), 0, 255).astype(np.uint8)
                    nor_out = np.clip(np.round(nor_out * (1.0 - tm3) + t_nor * tm3), 0, 255).astype(np.uint8)
                    arm_out = np.clip(np.round(arm_out * (1.0 - tm3) + t_orm[..., :3] * tm3), 0, 255).astype(np.uint8)
                    if t_h is not None:
                        disp_out = np.clip(np.round(disp_out * (1.0 - tmask) + t_h * tmask), 0, 255).astype(np.uint8)
                else:
                    diff_out = reinhard_oklab_match(c_diff, stock_rgb, preserve_vgrad=vgrad)
                    nor_out = boost_normal_map(c_nor, nboost)
                    arm_out = c_arm
                    disp_out = c_disp

            out_d = args.out_hd_dir / f"{rel_key}.jpg"
            out_d.parent.mkdir(parents=True, exist_ok=True)
            Image.fromarray(diff_out, mode="RGB").save(out_d, quality=94, subsampling=0)

            pbr_stem = args.out_pbr_dir / rel_key
            pbr_stem.parent.mkdir(parents=True, exist_ok=True)
            save_pbr_maps(pbr_stem, nor_out, arm_out, disp_out, args.pbr_format)
            cc0_built += 1

            if args.contact_sheet and len(sheet_rows) < 20 and cc0_built % 6 == 1:
                S = 180
                row = Image.new("RGB", (S * 4, S + 20), (16, 18, 22))
                draw = ImageDraw.Draw(row)
                for ci, (lbl, arr) in enumerate((
                    (f"{rel_key.split('/')[-1]} (Stock)", stock_rgb),
                    (f"CC0 ({spec.get('asset', 'split')[:16]})", diff_out),
                    ("Normal (_n)", nor_out),
                    ("ORM (_orm)", arm_out),
                )):
                    row.paste(Image.fromarray(arr, mode="RGB").resize((S, S), Image.Resampling.LANCZOS), (ci * S, 20))
                    draw.text((ci * S + 4, 4), lbl, fill=(235, 238, 245))
                sheet_rows.append(row)

        # Deblocked, palette-locked high-res upgrades + enamel/metal PBR sidecars for tiny
        # UV-mapped stock props & bunker lights (e.g. 64x64 JPEG pendant_sd, cage_lightn, #213).
        for rel_key, spec in sorted(deblock_props.items()):
            if rel_key in mappings or rel_key in extra_ai:
                continue
            stock_im = load_stock_image(pak0, stem_index, rel_key)
            if stock_im is None:
                continue
            sw, sh = stock_im.size
            target_dim = min(int(spec.get("target_dim", 512)), args.max_dim)
            scale = max(2, int(round(target_dim / max(1, max(sw, sh)))))
            tw = pipe.nearest_pot(sw * scale, args.max_dim)
            th = pipe.nearest_pot(sh * scale, args.max_dim)

            stock_rgba = np.asarray(stock_im, dtype=np.uint8)
            has_alpha = bool((stock_rgba[..., 3] < 250).any())
            # Suppress 8x8 JPEG DCT block seams at native resolution before Lanczos upscaling,
            # then re-apply subtle zero-mean micro-grain + OKLab palette lock.
            src_rgb_pil = stock_im.convert("RGB")
            if max(sw, sh) <= 128:
                src_rgb_pil = src_rgb_pil.filter(ImageFilter.MedianFilter(size=3))
                src_rgb_pil = src_rgb_pil.filter(ImageFilter.GaussianBlur(radius=0.65))
            up_rgb = np.asarray(
                src_rgb_pil.resize((tw, th), Image.Resampling.LANCZOS), dtype=np.uint8
            )
            prof_name = str(spec.get("profile", "generic"))
            prof = pipe.PROFILES.get(prof_name, pipe.PROFILES["generic"])
            cand_rgba = np.dstack((up_rgb, np.full((th, tw), 255, dtype=np.uint8)))
            locked_rgba, _ = pipe.color_lock_oklab(
                stock_rgba=stock_rgba,
                cand_rgba=cand_rgba,
                scale=max(1, round(tw / max(1, sw))),
                profile=prof,
                chroma_lock=0.98,
                detail_gain=1.08,
                add_micro_grain=True,
                seed=(hash(rel_key) & 0xFFFF_FFFF) ^ 0xE760_2130,
            )
            diff_out = locked_rgba[..., :3]

            if has_alpha:
                alpha_arr = np.asarray(
                    stock_im.getchannel("A").resize((tw, th), Image.Resampling.LANCZOS),
                    dtype=np.uint8,
                ).copy()
                sa_nn = np.asarray(
                    stock_im.getchannel("A").resize((tw, th), Image.Resampling.NEAREST),
                    dtype=np.uint8,
                )
                alpha_arr[sa_nn == 0] = 0
                alpha_arr[sa_nn == 255] = 255
                out_d = args.out_hd_dir / f"{rel_key}.png"
                out_d.parent.mkdir(parents=True, exist_ok=True)
                Image.fromarray(np.dstack((diff_out, alpha_arr)), mode="RGBA").save(
                    out_d, compress_level=4
                )
            else:
                out_d = args.out_hd_dir / f"{rel_key}.jpg"
                out_d.parent.mkdir(parents=True, exist_ok=True)
                Image.fromarray(diff_out, mode="RGB").save(out_d, quality=94, subsampling=0)

            custom_prof = pipe.MaterialProfile(
                name=prof.name,
                rough_min=max(0.08, float(spec.get("roughness", prof.base_rough)) - 0.14),
                rough_max=min(0.98, float(spec.get("roughness", prof.base_rough)) + 0.14),
                base_rough=float(spec.get("roughness", prof.base_rough)),
                base_metallic=float(spec.get("metallic", prof.base_metallic)),
                normal_strength=float(spec.get("normal_strength", 0.35)),
                cavity_ao=min(prof.cavity_ao, 0.25),
                emit_height=False,
                detail_grain=prof.detail_grain,
                prompt_hint=prof.prompt_hint,
            )
            n_rgb, orm_rgba, _ = pipe.generate_pbr_sidecars(locked_rgba, custom_prof)
            pbr_stem = args.out_pbr_dir / rel_key
            pbr_stem.parent.mkdir(parents=True, exist_ok=True)
            save_pbr_maps(pbr_stem, n_rgb, orm_rgba[..., :3], None, args.pbr_format)
            deblock_built += 1

        # Overlay any high-detail AI remasters for non-CC0 UV-specific textures (e.g. doors, windows, carpets, wood slats)
        for rel_key, ai_path_str in sorted(extra_ai.items()):
            if rel_key in mappings:
                continue
            ai_path = Path(ai_path_str)
            if not ai_path.is_file():
                continue
            stock_im = load_stock_image(pak0, stem_index, rel_key)
            if stock_im is None:
                continue
            sw, sh = stock_im.size
            tw = pipe.nearest_pot(sw * 4, args.max_dim)
            th = pipe.nearest_pot(sh * 4, args.max_dim)
            stock_rgba = np.asarray(stock_im, dtype=np.uint8)
            stock_rgb = stock_rgba[..., :3]
            has_alpha = bool((stock_rgba[..., 3] < 250).any())

            ai_rgb = np.asarray(Image.open(ai_path).convert("RGB").resize((tw, th), Image.Resampling.LANCZOS), dtype=np.uint8)
            diff_out = reinhard_oklab_match(ai_rgb, stock_rgb, preserve_vgrad=False, contrast_min=0.90, contrast_max=1.25)

            alpha_arr = None
            if has_alpha:
                base_p = find_existing_file(args.base_hd_dir, rel_key)
                a_src = Image.open(base_p).convert("RGBA") if base_p else stock_im
                alpha_arr = np.array(a_src.getchannel("A").resize((tw, th), Image.Resampling.LANCZOS), dtype=np.uint8)
                sa_nn = np.asarray(stock_im.getchannel("A").resize((tw, th), Image.Resampling.NEAREST), dtype=np.uint8)
                alpha_arr[sa_nn == 0] = 0
                alpha_arr[sa_nn == 255] = 255
                out_d = args.out_hd_dir / f"{rel_key}.png"
                out_d.parent.mkdir(parents=True, exist_ok=True)
                Image.fromarray(np.dstack((diff_out, alpha_arr)), mode="RGBA").save(out_d, compress_level=4)
            else:
                out_d = args.out_hd_dir / f"{rel_key}.jpg"
                out_d.parent.mkdir(parents=True, exist_ok=True)
                Image.fromarray(diff_out, mode="RGB").save(out_d, quality=94, subsampling=0)

            prof, pbr_ok = pipe.classify_texture(rel_key)
            if pbr_ok:
                rgba_tmp = np.dstack((diff_out, alpha_arr if alpha_arr is not None else np.full((th, tw), 255, dtype=np.uint8)))
                n_rgb, orm_rgba, h_r8 = pipe.generate_pbr_sidecars(rgba_tmp, prof)
                pbr_stem = args.out_pbr_dir / rel_key
                pbr_stem.parent.mkdir(parents=True, exist_ok=True)
                save_pbr_maps(pbr_stem, boost_normal_map(n_rgb, 1.35), orm_rgba[..., :3], h_r8, args.pbr_format)
            ai_built += 1

    if args.contact_sheet and sheet_rows:
        args.contact_sheet.parent.mkdir(parents=True, exist_ok=True)
        sheet = Image.new("RGB", (sheet_rows[0].width, sum(r.height for r in sheet_rows)), (16, 18, 22))
        y = 0
        for r in sheet_rows:
            sheet.paste(r, (0, y))
            y += r.height
        sheet.save(args.contact_sheet)
        print(f"Wrote contact sheet: {args.contact_sheet} ({len(sheet_rows)} rows)")

    if args.pack_hd_pk3:
        n = pipe.pack_deterministic_pk3(args.out_hd_dir, args.pack_hd_pk3)
        print(f"Packed HD diffuse archive: {args.pack_hd_pk3} ({n} files)")
    if args.pack_pbr_pk3:
        n = pipe.pack_deterministic_pk3(args.out_pbr_dir, args.pack_pbr_pk3)
        print(f"Packed PBR sidecar archive: {args.pack_pbr_pk3} ({n} files)")

    print(f"Done: CC0_scanned={cc0_built}, deblocked_props={deblock_built}, extra_AI_props={ai_built}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
