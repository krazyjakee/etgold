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
import io
import json
import math
import os
import re
import shutil
import sys
import zipfile
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image, ImageDraw
from scipy import ndimage

sys.path.insert(0, str(Path(__file__).resolve().parent))
import audit_map_coverage as amc
import build_hd_pbr_pack as pipe

IMAGE_EXTS = (".jpg", ".jpeg", ".tga", ".png")
STOCK_MAPS = ("battery", "oasis", "goldrush", "radar", "fueldump", "railgun")

# Tokens that should NOT be sent through generative AI remastering (particles, additive glows,
# 2D HUD/UI, skyboxes, clip/common shaders, detail noise maps).
SKIP_SUBSTRS = (
    "textures/common/",
    "textures/skies/",
    "textures/sfx/",
    "textures/liquids",
    "textures/effects/",
    "textures/lights/",
    "textures/detail_sd/",
    "gfx/",
    "ui/",
    "icons/",
    "sprites/",
    "fonts/",
    "hud_",
    "crosshair",
    "flare",
    "corona",
    "spark",
    "flame",
    "envmap",
    ".blend",
    "blendn",
    "glow",
)

# Paths under models/ that are genuinely 3D world/character/equipment textures and must NEVER
# be caught by particle/HUD substring filters.
NEVER_SKIP_PREFIXES = (
    "models/multiplayer/smokebomb/",
    "models/multiplayer/smokegrenade/",
    "models/players/hud/",
)

# Multi-material hero vehicle & large prop UV atlases that require 2K (2048px) target resolution
# and overlapping square sub-tile generation so large surfaces (e.g. truck canvas roof, tank hull)
# have crisp close-range texel density and accurate per-region materials.
FOLIAGE_MAPOBJECT_TOKENS = (
    "plants_sd/",
    "/tree/",
    "tree_",
    "trees_sd/",
)

HERO_ATLAS_PROMPT_HINTS: dict[str, str] = {
    "models/mapobjects/blitz_sd/blitz_sd": (
        "multi-material WWII German Opel Blitz military truck UV atlas: weathered dark matte painted "
        "steel cab/hood/fenders with subtle rivets and chipped paint, heavy woven olive-khaki military "
        "canvas tarp roof with realistic fine cloth weave and natural folds, weathered rough-sawn wooden "
        "cargo bed planks with wood grain, vulcanized rubber tire treads and stamped steel wheel rim, "
        "and glass headlight lens"
    ),
    "models/mapobjects/blitz_sd/blitz_sd_interior02": (
        "multi-material WWII military truck interior UV atlas: olive-drab woven canvas interior lining "
        "with stitched seams and folds, dark worn painted steel roof bows, and weathered wooden cargo planks"
    ),
    "models/mapobjects/cab_sd/part1": (
        "WWII armored railway locomotive UV atlas: weathered dark painted steel armor plates with rivets, "
        "weld seams, chipped paint, soot, subtle oil streaks, and mechanical iron fittings"
    ),
    "models/mapobjects/cab_sd/part2": (
        "WWII armored railway locomotive UV atlas: dark painted heavy steel hull panels, bolted hatches, "
        "exhaust grime, worn metal edges, and industrial machinery vents"
    ),
    "models/mapobjects/cab_sd/trailer": (
        "WWII railway flatcar & gun carriage UV atlas: weathered dark steel structural beams, rivets, "
        "chipped military paint, rust flecks, and rough-sawn weathered wooden decking planks"
    ),
    "models/mapobjects/pak75_sd/pak75": (
        "WWII PaK 75 anti-tank gun UV atlas: matte painted military ordnance steel gun shield and barrel "
        "with rivets, weld seams, chipped paint wear, mechanical breech bolts, and rubber tire treads"
    ),
    "models/mapobjects/portable_radar_sd/portable_radar_sd": (
        "WWII military radar & radio equipment UV atlas: matte olive-drab painted steel casing, riveted "
        "panels, brushed metal dials and mesh vents, and weathered stencil markings"
    ),
    "models/mapobjects/pump_sd/bottom": (
        "WWII industrial water pump machinery UV atlas: weathered cast iron and painted steel housing, "
        "bolted pipe flanges, subtle rust, oil grime, and worn metal fittings"
    ),
    "models/mapobjects/radios_sd/crate": (
        "WWII military supply crate and field radio UV atlas: weathered rough-sawn wooden crate planks "
        "with wood grain, nailed battens, stenciled markings, and dark painted metal latches"
    ),
    "models/mapobjects/rocks_sd/rock_snow_big": (
        "natural rough alpine granite rock boulder UV atlas with crisp crystalline mineral grain, "
        "fractured strata cracks, and dusted snow patches"
    ),
    "models/mapobjects/tanks_sd/churchill_flat": (
        "WWII British Churchill heavy tank UV atlas: matte olive painted rolled steel armor plates, "
        "rivets, weld beads, chipped paint, mud and dust weathering, dark steel tracks, and stowed gear"
    ),
    "models/mapobjects/tanks_sd/churchill_flat_oasis": (
        "WWII desert British Churchill tank UV atlas: sun-faded sand-tan matte painted steel armor plates, "
        "rivets, weld seams, chipped primer, desert sand dust in crevices, and dark worn steel tracks"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_additions_desert": (
        "WWII desert Jagdpanther tank stowage & exterior fittings UV atlas: sand-tan painted steel tools, "
        "spare track links, tow cables, exhaust shrouds, wooden tool handles, and desert dust wear"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_additions_temperate": (
        "WWII Jagdpanther tank stowage & exterior fittings UV atlas: matte military painted steel tools, "
        "spare track links, braided steel tow cables, exhaust shrouds, and weathered wood handles"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_full": (
        "WWII desert Jagdpanther tank destroyer UV atlas: matte desert-tan and olive camouflage painted "
        "rolled steel armor plates, weld beads, bolt heads, chipped paint wear, and heavy steel tracks"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_full_temperate": (
        "WWII temperate Jagdpanther tank destroyer UV atlas: matte military camouflaged rolled steel armor "
        "plates, weld seams, bolt heads, mud grime, chipped paint edges, and dark steel tracks"
    ),
}

# Per-quadrant spatial material hints for 2x2 hero atlases where each quadrant holds different materials.
HERO_SUBTILE_HINTS: dict[str, dict[str, str]] = {
    "models/mapobjects/blitz_sd/blitz_sd": {
        "0_0": "TOP-LEFT quadrant of Opel Blitz UV atlas: dark matte painted steel cab roof, door panel, window frame, and louver vent — render realistic fine painted metal grain, subtle panel seams, and gentle micro-wear (no burlap/cloth).",
        "1_0": "TOP-RIGHT quadrant of Opel Blitz UV atlas: vulcanized rubber truck tire sidewall with molded tread and stamped painted steel wheel rim, plus dark painted steel hood/side panels with fine rivets and scratches.",
        "0_1": "BOTTOM-LEFT quadrant of Opel Blitz UV atlas: stamped dark steel radiator grille bars, round glass headlight lens with reflector facets, dark painted bumper/trim strips, and rubber tire tread band.",
        "1_1": "BOTTOM-RIGHT quadrant of Opel Blitz UV atlas: heavy woven olive-khaki military canvas tarp roof with realistic fine textile cloth weave, stitched seams, and crisp natural fabric folds (matte cloth, NOT metal), plus weathered rough-sawn wooden cargo bed planks with natural wood grain at the bottom.",
    },
}


def is_skipped_stem(stem: str) -> bool:
    s = stem.lower()
    if any(s.startswith(p) for p in NEVER_SKIP_PREFIXES):
        return False
    if "smoke" in s:
        return True
    return any(tok in s for tok in SKIP_SUBSTRS)


def is_hero_2k_atlas(stem: str, sw: int, sh: int) -> bool:
    s = stem.lower()
    if max(sw, sh) >= 1024:
        return True
    if s.startswith("models/mapobjects/") and max(sw, sh) >= 512:
        if not any(tok in s for tok in FOLIAGE_MAPOBJECT_TOKENS):
            return True
    return False


def compute_subtile_boxes(tw: int, th: int, is_hero: bool, is_tiling: bool) -> list[dict[str, Any]]:
    """Computes overlapping 1:1 square sub-tile boxes (in target pixel coords) for 2K hero atlases
    and 2:1 / 1:2 non-tiling UV atlases so every sub-tile gets full 1024x1024 AI resolution with
    generous cosine-feathered overlap and zero aspect distortion."""
    boxes: list[dict[str, Any]] = []
    if is_hero and tw >= 2048 and th >= 2048:
        # 2x2 overlapping square quadrants (1152x1152 each on 2048x2048 -> 256px interior overlap)
        tile_sz = int(round(tw * 0.5625))  # 1152 for 2048
        xs = [0, tw - tile_sz]
        ys = [0, th - tile_sz]
        for gy, y0 in enumerate(ys):
            for gx, x0 in enumerate(xs):
                boxes.append({"id": f"{gx}_{gy}", "box": [x0, y0, x0 + tile_sz, y0 + tile_sz]})
        return boxes
    if not is_tiling and tw == 2 * th and th >= 512:
        # 2:1 horizontal UV atlas (e.g. 2048x1024 or 1024x512): 3 overlapping 1:1 square tiles
        tile_sz = th
        for gx, x0 in enumerate((0, th // 2, tw - tile_sz)):
            boxes.append({"id": f"{gx}_0", "box": [x0, 0, x0 + tile_sz, tile_sz]})
        return boxes
    if not is_tiling and th == 2 * tw and tw >= 512:
        # 1:2 vertical UV atlas (e.g. 1024x2048 or 512x1024): 3 overlapping 1:1 square tiles
        tile_sz = tw
        for gy, y0 in enumerate((0, tw // 2, th - tile_sz)):
            boxes.append({"id": f"0_{gy}", "box": [0, y0, tile_sz, y0 + tile_sz]})
        return boxes
    return boxes

# Prefixes that are UV-mapped objects/doors/trims/props (never wrap-padded as seamless tiles).
NON_TILING_HINTS = (
    "models/",
    "textures/props",
    "textures/doors",
    "textures/egypt_door",
    "textures/egypt_props",
    "textures/egypt_windows",
    "textures/egypt_trim",
    "textures/xlab_props",
    "textures/alpha/",
    "textures/chat/",
    "textures/chateau/",
    "textures/signs",
    "window",
    "door",
    "crate",
    "box_",
    "barrel",
    "sign",
    "poster",
    "trim",
    "ladder",
    "grate",
    "fence",
    "carpet",
    "panel",
    "switch",
    "gauge",
    "meter",
    "clock",
    "book",
    "bed",
    "pillow",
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


# ---------------------------------------------------------------------------
# Palette-locked pre-AI conditioning primitives
# ---------------------------------------------------------------------------


def bilateral_2d(img: np.ndarray, radius: int, sigma_s: float, sigma_r: float) -> np.ndarray:
    h, w = img.shape
    pad = np.pad(img, radius, mode="edge")
    out = np.zeros_like(img, dtype=np.float32)
    wsum = np.zeros_like(img, dtype=np.float32)
    inv_2s2 = 1.0 / (2.0 * sigma_s * sigma_s)
    inv_2r2 = 1.0 / (2.0 * sigma_r * sigma_r)
    for dy in range(-radius, radius + 1):
        for dx in range(-radius, radius + 1):
            sw = math.exp(-(dx * dx + dy * dy) * inv_2s2)
            shifted = pad[radius + dy : radius + dy + h, radius + dx : radius + dx + w]
            diff = shifted - img
            rw = np.exp(-(diff * diff) * inv_2r2)
            wt = sw * rw
            out += shifted * wt
            wsum += wt
    return out / np.maximum(wsum, 1e-8)


def deblock_jpeg_8x8(L: np.ndarray, threshold: float = 0.028, strength: float = 0.65) -> np.ndarray:
    out = L.copy()
    h, w = out.shape
    for x in range(8, w - 1, 8):
        p1, p0, q0, q1 = out[:, x - 2], out[:, x - 1], out[:, x], out[:, x + 1]
        step = np.abs(q0 - p0)
        flat_l = np.abs(p0 - p1)
        flat_r = np.abs(q1 - q0)
        mask = (step < threshold) & (flat_l < threshold * 0.9) & (flat_r < threshold * 0.9)
        delta = np.clip((q0 - p0) * 0.5 * strength, -threshold * 0.4, threshold * 0.4)
        out[:, x - 1] = np.where(mask, p0 + delta, p0)
        out[:, x] = np.where(mask, q0 - delta, q0)
    for y in range(8, h - 1, 8):
        p1, p0, q0, q1 = out[y - 2, :], out[y - 1, :], out[y, :], out[y + 1, :]
        step = np.abs(q0 - p0)
        flat_t = np.abs(p0 - p1)
        flat_b = np.abs(q1 - q0)
        mask = (step < threshold) & (flat_t < threshold * 0.9) & (flat_b < threshold * 0.9)
        delta = np.clip((q0 - p0) * 0.5 * strength, -threshold * 0.4, threshold * 0.4)
        out[y - 1, :] = np.where(mask, p0 + delta, p0)
        out[y, :] = np.where(mask, q0 - delta, q0)
    return out


def catmull_rom_resize(img: np.ndarray, new_h: int, new_w: int) -> np.ndarray:
    """Separable Catmull-Rom (Keys a=-0.5) bicubic resampling with exact partition of unity."""

    def weights(t: np.ndarray):
        t2 = t * t
        t3 = t2 * t
        w0 = -0.5 * t + 1.0 * t2 - 0.5 * t3
        w1 = 1.0 - 2.5 * t2 + 1.5 * t3
        w2 = 0.5 * t + 2.0 * t2 - 1.5 * t3
        w3 = -0.5 * t2 + 0.5 * t3
        return w0, w1, w2, w3

    def resample_1d(arr: np.ndarray, out_n: int, axis: int) -> np.ndarray:
        arr = np.moveaxis(arr, axis, 0)
        in_n = arr.shape[0]
        coords = (np.arange(out_n, dtype=np.float32) + 0.5) * (in_n / out_n) - 0.5
        i1 = np.floor(coords).astype(np.int32)
        t = (coords - i1).astype(np.float32)
        w0, w1, w2, w3 = weights(t)
        shape_w = (out_n,) + (1,) * (arr.ndim - 1)
        idx = lambda k: np.clip(k, 0, in_n - 1)
        res = (
            arr[idx(i1 - 1)] * w0.reshape(shape_w)
            + arr[idx(i1)] * w1.reshape(shape_w)
            + arr[idx(i1 + 1)] * w2.reshape(shape_w)
            + arr[idx(i1 + 2)] * w3.reshape(shape_w)
        )
        return np.moveaxis(res, 0, axis)

    tmp = resample_1d(img, new_w, axis=1)
    return resample_1d(tmp, new_h, axis=0)


def cas_sharpen_luma(L: np.ndarray, sharpness: float = 0.60) -> np.ndarray:
    p = np.pad(L, 1, mode="edge")
    c = L
    n, s, w, e = p[:-2, 1:-1], p[2:, 1:-1], p[1:-1, :-2], p[1:-1, 2:]
    mn = np.minimum(np.minimum(np.minimum(n, s), np.minimum(w, e)), c)
    mx = np.maximum(np.maximum(np.maximum(n, s), np.maximum(w, e)), c)
    hi = max(float(np.percentile(L, 99.5)), 0.1)
    mn_n = np.clip(mn / hi, 0.0, 1.0)
    mx_n = np.clip(mx / hi, 0.0, 1.0)
    amp = np.sqrt(np.clip(np.minimum(mn_n, 1.0 - mx_n) / np.maximum(mx_n, 1e-4), 0.0, 1.0))
    peak = -(1.0 / (8.0 - 3.0 * np.clip(sharpness, 0.0, 1.0)))
    wt = amp * peak
    num = c + wt * (n + s + w + e)
    return np.clip(num / (1.0 + 4.0 * wt), 0.0, 1.0)


def transparent_rgb_has_content(rgba: np.ndarray, mean_floor: float = 0.06, std_floor: float = 0.04) -> bool:
    """Whether the stock artist painted real colour under the transparent (alpha <= 12) pixels.

    Many stock textures carry a mask in alpha while their RGB is a complete image drawn opaque by
    some shader: `textures/props/hay` (`implicitMap -`), weapon skins with reflection masks, and
    foliage / grille cards painted edge to edge. Replacing that RGB with the nearest opaque pixel
    turns it into faceted Voronoi shards (the scrambled Iron Valley barn bales). Only empty
    (near-black, flat) transparent RGB needs the dark-fringe fill.
    """
    transparent = rgba[..., 3] <= 12
    if not transparent.any():
        return False
    lum = rgba[..., :3][transparent].astype(np.float32) @ np.array([0.2126, 0.7152, 0.0722], np.float32) / 255.0
    return bool(lum.mean() > mean_floor or lum.std() > std_floor)


def dilate_rgb_into_transparent(rgba: np.ndarray) -> np.ndarray:
    """Fills empty alpha==0 pixels with nearest opaque RGB color so AI never creates dark cutout
    fringes. RGB painted under the alpha (see `transparent_rgb_has_content`) is kept as authored."""
    rgb = rgba[..., :3].copy()
    opaque = rgba[..., 3] > 12
    if opaque.all() or not opaque.any() or transparent_rgb_has_content(rgba):
        return rgb
    _, indices = ndimage.distance_transform_edt(~opaque, return_indices=True)
    return rgb[indices[0], indices[1]]


def compute_tile_pack(w: int, h: int) -> tuple[int, int]:
    """Computes integer repeat counts `(nx, ny)` that pack a non-square texture cleanly into a
    1:1 square canvas (zero aspect distortion for square AI image generators)."""
    if w == h:
        return (1, 1)
    if w < h:
        nx = max(1, min(8, int(round(h / max(1, w)))))
        return (nx, 1)
    ny = max(1, min(8, int(round(w / max(1, h)))))
    return (1, ny)


def is_tiling_texture(stem: str, has_alpha: bool) -> bool:
    if has_alpha:
        return False
    low = stem.lower()
    return not any(tok in low for tok in NON_TILING_HINTS)


def pre_condition_stock(
    stock_rgba: np.ndarray,
    is_jpeg: bool,
    has_alpha: bool,
    is_tiling: bool,
) -> tuple[np.ndarray, tuple[int, int], int]:
    """Produces a strictly palette-locked 1:1 square pre-AI conditioned RGB uint8 image.

    Returns `(pre_ai_rgb, tile_pack, wrap_pad_px)` where `wrap_pad_px` is in pre-AI pixel space.
    """
    sh, sw = stock_rgba.shape[:2]
    rgb_u8 = dilate_rgb_into_transparent(stock_rgba) if has_alpha else stock_rgba[..., :3]
    rgb = rgb_u8.astype(np.float32) / 255.0

    lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(rgb))
    L, a, b = lab[..., 0], lab[..., 1], lab[..., 2]

    if is_jpeg:
        L_clean = deblock_jpeg_8x8(L, threshold=0.028, strength=0.65)
        L_clean = bilateral_2d(L_clean, radius=2, sigma_s=1.25, sigma_r=0.015)
        a_clean = bilateral_2d(a, radius=2, sigma_s=1.9, sigma_r=0.020)
        b_clean = bilateral_2d(b, radius=2, sigma_s=1.9, sigma_r=0.020)
    else:
        # Lossless TGA: light denoise only so crisp painted details stay intact.
        L_clean = bilateral_2d(L, radius=1, sigma_s=1.0, sigma_r=0.010)
        a_clean = bilateral_2d(a, radius=1, sigma_s=1.2, sigma_r=0.012)
        b_clean = bilateral_2d(b, radius=1, sigma_s=1.2, sigma_r=0.012)

    # Zero-mean local micro-contrast + exact mean lock (zero brightness or hue shift).
    blur_mode = "wrap" if is_tiling else "nearest"
    L_low = ndimage.gaussian_filter(L_clean, sigma=3.5, mode=blur_mode)
    L_enh = np.clip(L_clean + 0.28 * (L_clean - L_low), 0.0, 1.0)
    L_enh = np.clip(L_enh + (L.mean() - L_enh.mean()), 0.0, 1.0)

    # 2x Catmull-Rom pre-scale (capped at 512 on the larger edge before square packing).
    scale_pre = 2 if max(sw, sh) <= 256 else 1
    pw, ph = sw * scale_pre, sh * scale_pre
    lab_clean = np.stack((L_enh, a_clean, b_clean), axis=-1)
    if scale_pre > 1:
        lab_pre = catmull_rom_resize(lab_clean, ph, pw)
    else:
        lab_pre = lab_clean

    L_pre = cas_sharpen_luma(np.clip(lab_pre[..., 0], 0.0, 1.0), sharpness=0.60)
    L_pre = np.clip(L_pre + (L.mean() - L_pre.mean()), 0.0, 1.0)
    out_lin = pipe.oklab_to_linear_rgb(np.stack((L_pre, lab_pre[..., 1], lab_pre[..., 2]), axis=-1))
    pre_u8 = np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)

    # Pack into 1:1 square so AI image generation keeps exact square pixels with zero distortion.
    nx, ny = compute_tile_pack(pw, ph)
    if nx > 1 or ny > 1:
        pre_sq = np.tile(pre_u8, (ny, nx, 1))
    else:
        pre_sq = pre_u8

    # Optional subtle toroidal wrap-pad (1/16 edge) for square seamless world textures so AI
    # never creates visible border seams when tiling.
    wrap_pad = 0
    if is_tiling and nx == 1 and ny == 1 and pre_sq.shape[0] == pre_sq.shape[1]:
        wrap_pad = max(16, pre_sq.shape[0] // 16)
        pre_sq = np.pad(pre_sq, ((wrap_pad, wrap_pad), (wrap_pad, wrap_pad), (0, 0)), mode="wrap")

    return pre_sq, (nx, ny), wrap_pad


def build_remaster_prompt(
    stem: str,
    profile: pipe.MaterialProfile,
    tile_pack: tuple[int, int],
    has_alpha: bool,
    is_tiling: bool,
    subtile_id: str | None = None,
) -> str:
    nx, ny = tile_pack
    mat_hint = HERO_ATLAS_PROMPT_HINTS.get(stem.lower(), profile.prompt_hint)
    subtile_note = ""
    if subtile_id is not None:
        specific = HERO_SUBTILE_HINTS.get(stem.lower(), {}).get(subtile_id)
        if specific:
            subtile_note = f" SUB-TILE FOCUS: {specific}"
        else:
            subtile_note = (
                " This image is a cropped 1:1 square sub-tile of a larger 2K UV atlas; preserve exact "
                "pixel alignment up to all 4 edges with zero borders so overlapping tiles stitch seamlessly."
            )
    layout_note = (
        f"The input image contains a {nx}x{ny} repeated grid of the exact same texture strip/panel; "
        f"preserve every single repeated tile in its exact {nx}x{ny} grid alignment."
        if (nx > 1 or ny > 1)
        else "Keep the EXACT 1:1 orthographic flat UV layout, proportions, and pixel alignment of every feature."
    )
    tiling_note = (
        "Seamless edge-to-edge tiling game texture with zero visible borders or seams."
        if is_tiling
        else "Flat edge-to-edge orthographic UV texture filling the entire frame with no borders or margins."
    )
    alpha_note = (
        " This texture uses an alpha cutout mask in-game; keep clean, crisp edges around solid silhouettes "
        "and keep background fill colors solid and consistent with the input."
        if has_alpha
        else ""
    )
    return (
        f"Upscale and enhance the attached low-resolution UV texture into a modern, ultra-crisp, "
        f"photorealistic high-resolution (1024x1024, 1:1 square) flat orthographic PBR diffuse albedo texture. "
        f"Material feel: {mat_hint}.{subtile_note} "
        f"{layout_note} {tiling_note}{alpha_note} "
        f"STRICT COLOR & LIGHTING LOCK: preserve the EXACT original color palette, value/darkness, hue, "
        f"and exact scuff/stain/seam positions of the input. Do NOT brighten or darken the image, do NOT shift hue, "
        f"do NOT add dramatic directional lighting, spotlights, vignettes, or extra cast shadows. "
        f"Synthesize sharp, modern photorealistic high-frequency and mid-frequency physical surface detail "
        f"(fine woven cloth fibers, natural wood grain, painted metal micro-scratches, chipped paint, crisp rivets, "
        f"vulcanized rubber tread, mortar grit) accurately matching each distinct material region in the input."
    )


def prepare_subtile_pre_ai_images(
    stock_rgba: np.ndarray,
    is_jpeg: bool,
    has_alpha: bool,
    tw: int,
    th: int,
    subtile_boxes: list[dict[str, Any]],
    out_dir: Path,
    stem: str,
    overwrite: bool = False,
) -> list[dict[str, Any]]:
    """Prepares palette-locked 1:1 square pre-AI conditioned crops for every overlapping sub-tile."""
    sh, sw = stock_rgba.shape[:2]
    rgb_u8 = dilate_rgb_into_transparent(stock_rgba) if has_alpha else stock_rgba[..., :3]
    rgb = rgb_u8.astype(np.float32) / 255.0
    lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(rgb))
    L, a, b = lab[..., 0], lab[..., 1], lab[..., 2]
    if is_jpeg:
        L_clean = deblock_jpeg_8x8(L, threshold=0.028, strength=0.65)
        L_clean = bilateral_2d(L_clean, radius=2, sigma_s=1.25, sigma_r=0.015)
        a_clean = bilateral_2d(a, radius=2, sigma_s=1.9, sigma_r=0.020)
        b_clean = bilateral_2d(b, radius=2, sigma_s=1.9, sigma_r=0.020)
    else:
        L_clean = bilateral_2d(L, radius=1, sigma_s=1.0, sigma_r=0.010)
        a_clean = bilateral_2d(a, radius=1, sigma_s=1.2, sigma_r=0.012)
        b_clean = bilateral_2d(b, radius=1, sigma_s=1.2, sigma_r=0.012)
    L_low = ndimage.gaussian_filter(L_clean, sigma=3.5, mode="nearest")
    L_enh = np.clip(L_clean + 0.28 * (L_clean - L_low), 0.0, 1.0)
    L_enh = np.clip(L_enh + (L.mean() - L_enh.mean()), 0.0, 1.0)
    # Upscale full cleaned atlas to 1024-scale base (or target/2) before cropping square subtiles
    pre_full_w = max(sw, min(tw, 1024 if tw >= 2048 else tw))
    pre_full_h = max(sh, min(th, 1024 if th >= 2048 else th))
    # Preserve exact aspect ratio of target
    if tw >= th:
        pre_full_w = min(tw, 1024)
        pre_full_h = max(1, int(round(pre_full_w * th / tw)))
    else:
        pre_full_h = min(th, 1024)
        pre_full_w = max(1, int(round(pre_full_h * tw / th)))
    lab_clean = np.stack((L_enh, a_clean, b_clean), axis=-1)
    if (pre_full_w, pre_full_h) != (sw, sh):
        lab_pre = catmull_rom_resize(lab_clean, pre_full_h, pre_full_w)
    else:
        lab_pre = lab_clean
    L_pre = cas_sharpen_luma(np.clip(lab_pre[..., 0], 0.0, 1.0), sharpness=0.55)
    L_pre = np.clip(L_pre + (L.mean() - L_pre.mean()), 0.0, 1.0)
    out_lin = pipe.oklab_to_linear_rgb(np.stack((L_pre, lab_pre[..., 1], lab_pre[..., 2]), axis=-1))
    full_pre_u8 = np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)
    full_im = Image.fromarray(full_pre_u8, "RGB")

    out_tiles: list[dict[str, Any]] = []
    for sb in subtile_boxes:
        tid = sb["id"]
        x0, y0, x1, y1 = sb["box"]
        sx0 = int(round(x0 * pre_full_w / tw))
        sy0 = int(round(y0 * pre_full_h / th))
        sx1 = int(round(x1 * pre_full_w / tw))
        sy1 = int(round(y1 * pre_full_h / th))
        crop = full_im.crop((sx0, sy0, sx1, sy1))
        # Ensure clean >=512 square pre-AI input for crisp AI conditioning
        side = max(512, crop.width, crop.height)
        if crop.size != (side, side):
            crop = crop.resize((side, side), Image.Resampling.LANCZOS)
        tile_path = out_dir / f"{stem}__tile_{tid}.png"
        if not tile_path.is_file() or overwrite:
            tile_path.parent.mkdir(parents=True, exist_ok=True)
            crop.save(tile_path, compress_level=4)
        out_tiles.append({"id": tid, "box": [x0, y0, x1, y1], "pre_ai_path": str(tile_path)})
    return out_tiles


def stitch_ai_subtiles(
    tw: int,
    th: int,
    subtiles: list[dict[str, Any]],
    tile_paths: dict[str, Path],
) -> np.ndarray:
    """Cosine-feathered linear-RGB stitching of overlapping square AI sub-tiles into `(th, tw, 3)` sRGB float32."""
    acc = np.zeros((th, tw, 3), dtype=np.float64)
    wsum = np.zeros((th, tw, 1), dtype=np.float64)

    for st in subtiles:
        tid = st["id"]
        x0, y0, x1, y1 = st["box"]
        bw, bh = x1 - x0, y1 - y0
        p = tile_paths[tid]
        im = Image.open(p).convert("RGB").resize((bw, bh), Image.Resampling.LANCZOS)
        lin = pipe.srgb_to_linear(np.asarray(im, dtype=np.float32) / 255.0).astype(np.float64)

        # Raised-cosine feather ONLY along interior edges (edges touching full canvas border keep weight 1.0)
        wx = np.ones(bw, dtype=np.float64)
        wy = np.ones(bh, dtype=np.float64)
        fx = max(16, min(bw // 4, 256))
        fy = max(16, min(bh // 4, 256))
        ramp_x = 0.5 - 0.5 * np.cos(math.pi * np.linspace(0.0, 1.0, fx, dtype=np.float64))
        ramp_y = 0.5 - 0.5 * np.cos(math.pi * np.linspace(0.0, 1.0, fy, dtype=np.float64))
        if x0 > 0:
            wx[:fx] *= ramp_x
        if x1 < tw:
            wx[-fx:] *= ramp_x[::-1]
        if y0 > 0:
            wy[:fy] *= ramp_y
        if y1 < th:
            wy[-fy:] *= ramp_y[::-1]
        w2d = (wy[:, None] * wx[None, :])[:, :, None] + 1e-6

        acc[y0:y1, x0:x1, :] += lin * w2d
        wsum[y0:y1, x0:x1, :] += w2d

    stitched_lin = np.clip(acc / np.maximum(wsum, 1e-8), 0.0, 1.0).astype(np.float32)
    return np.clip(pipe.linear_to_srgb(stitched_lin), 0.0, 1.0)


def generate_pbr_sidecars_clean(
    hd_rgba: np.ndarray,
    profile: pipe.MaterialProfile,
    is_tiling: bool,
    stem: str = "",
) -> tuple[np.ndarray, np.ndarray, np.ndarray | None]:
    """Linear-RGB-correct multi-scale PBR sidecar synthesis with wrap/edge boundary discipline,
    Toksvig-inspired roughness compensation, and multi-material vehicle atlas awareness."""
    rgb_lin = pipe.srgb_to_linear(hd_rgba[..., :3].astype(np.float32) / 255.0)
    luma = 0.2126 * rgb_lin[..., 0] + 0.7152 * rgb_lin[..., 1] + 0.0722 * rgb_lin[..., 2]
    # Perceptual sqrt compression gives cleaner height steps in dark WWII textures
    h_base = np.sqrt(np.clip(luma, 0.0, 1.0))

    mode = "wrap" if is_tiling else "nearest"
    med = ndimage.gaussian_filter(h_base, sigma=1.6, mode=mode)
    broad = ndimage.gaussian_filter(h_base, sigma=5.0, mode=mode)

    def grad(arr: np.ndarray, step: int = 1) -> tuple[np.ndarray, np.ndarray]:
        if is_tiling:
            gx = np.roll(arr, -step, axis=1) - np.roll(arr, step, axis=1)
            gy = np.roll(arr, -step, axis=0) - np.roll(arr, step, axis=0)
        else:
            p = np.pad(arr, step, mode="edge")
            gx = p[step:-step, 2 * step :] - p[step:-step, : -2 * step]
            gy = p[2 * step :, step:-step] - p[: -2 * step, step:-step]
        return gx, gy

    gx_f, gy_f = grad(h_base, 1)
    gx_m, gy_m = grad(med, 1)
    gx_b, gy_b = grad(broad, 2)

    s = profile.normal_strength * 0.85
    # Multi-material vehicle atlases (canvas tarp + wood bed + painted steel cab) benefit from
    # crisp cloth/wood micro-relief without over-exaggerating cab metal gradients.
    is_mixed_vehicle = any(
        tok in stem.lower()
        for tok in ("blitz_sd", "cab_sd/trailer", "pak75_sd", "portable_radar_sd")
    )
    if is_mixed_vehicle:
        s = max(s, 1.35)
    nx = -(gx_f * 0.55 + gx_m * 0.75 + gx_b * 0.85) * s
    ny = -(gy_f * 0.55 + gy_m * 0.75 + gy_b * 0.85) * s
    nz = np.ones_like(nx)
    inv_len = 1.0 / np.sqrt(nx * nx + ny * ny + nz * nz + 1e-8)
    nx *= inv_len
    ny *= inv_len
    nz *= inv_len

    normal_rgb = np.stack(
        (
            np.clip(np.round((nx * 0.5 + 0.5) * 255.0), 0, 255),
            np.clip(np.round((ny * 0.5 + 0.5) * 255.0), 0, 255),
            np.clip(np.round((nz * 0.5 + 0.5) * 255.0), 129, 255),
        ),
        axis=-1,
    ).astype(np.uint8)

    # Cavity AO + Roughness (with mild normal-variance anti-aliasing to prevent shimmering)
    broad_dip = np.clip(broad - h_base, 0.0, 1.0)
    med_dip = np.clip(broad - med, 0.0, 1.0)
    wear = np.clip(h_base - broad, 0.0, 1.0)
    edge = np.clip(np.hypot(gx_f, gy_f), 0.0, 1.0)
    local_var = np.clip(np.abs(h_base - med) * 2.2 + np.abs(med - broad) * 1.4 + edge * 0.45, 0.0, 1.0)

    # Local mean normal length (Toksvig proxy: shorter averaged normal -> rougher surface)
    avg_nx = ndimage.gaussian_filter(nx, sigma=1.2, mode=mode)
    avg_ny = ndimage.gaussian_filter(ny, sigma=1.2, mode=mode)
    avg_nz = ndimage.gaussian_filter(nz, sigma=1.2, mode=mode)
    toksvig_var = np.clip(1.0 - np.sqrt(avg_nx * avg_nx + avg_ny * avg_ny + avg_nz * avg_nz), 0.0, 0.35)

    ao = np.clip(1.0 - (broad_dip * 0.7 + med_dip * 0.3) * profile.cavity_ao * 1.5, 0.48, 1.0)
    half_span = 0.5 * (profile.rough_max - profile.rough_min)
    variation = (local_var - 0.32) * 0.90 + broad_dip * 1.10 - wear * 0.60 + (0.5 - broad) * 0.20
    rough = np.clip(
        profile.base_rough + variation * half_span + toksvig_var * 0.6,
        profile.rough_min,
        profile.rough_max,
    )

    if profile.base_metallic > 0.01:
        metal = np.clip(profile.base_metallic * (1.0 - 0.35 * np.minimum(broad_dip, 0.65)), 0.0, 1.0)
    else:
        metal = np.zeros_like(h_base)

    # For mixed vehicle UV atlases (e.g. Opel Blitz with olive-khaki canvas tarp + wood planks +
    # dark painted steel cab), detect warm organic cloth/wood regions via OKLab warm chroma (`b > 0`)
    # so canvas & wood stay genuinely matte (`0.88–0.96`, metallic=0) rather than waxy painted steel.
    if is_mixed_vehicle:
        lab = pipe.linear_rgb_to_oklab(rgb_lin)
        warm_chroma = np.clip((lab[..., 2] - 0.012) / 0.032, 0.0, 1.0)
        warm_mask = ndimage.gaussian_filter(warm_chroma, sigma=2.5, mode="nearest")
        matte_cloth_rough = np.clip(0.89 + broad_dip * 0.06 + toksvig_var * 0.25, 0.86, 0.97)
        rough = rough * (1.0 - warm_mask) + matte_cloth_rough * warm_mask
        metal = metal * (1.0 - warm_mask)

    orm_rgba = np.stack(
        (
            np.clip(np.round(ao * 255.0), 0, 255),
            np.clip(np.round(rough * 255.0), 0, 255),
            np.clip(np.round(metal * 255.0), 0, 255),
            np.full_like(h_base, 255.0),
        ),
        axis=-1,
    ).astype(np.uint8)

    height_r8 = None
    if profile.emit_height:
        hf = h_base * 0.45 + med * 0.35 + broad * 0.20
        hmin, hmax = float(hf.min()), float(hf.max())
        hn = (hf - hmin) / (hmax - hmin) if (hmax - hmin) > 1e-4 else np.full_like(hf, 0.5)
        height_r8 = np.clip(np.round(hn * 255.0), 0, 255).astype(np.uint8)

    return normal_rgb, orm_rgba, height_r8


def hf_laplacian_std(pil_im: Image.Image) -> float:
    arr = np.asarray(pil_im.convert("L"), dtype=np.float32)
    return float(ndimage.laplace(arr).std())


# ---------------------------------------------------------------------------
# Progress dashboard (PROGRESS.md)
# ---------------------------------------------------------------------------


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


# ---------------------------------------------------------------------------
# Subcommands
# ---------------------------------------------------------------------------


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


from contextlib import contextmanager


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

    # 3. OKLab frequency-separation color lock (wrap for seamless tiles, nearest for UV props)
    ref_rgb_u8 = dilate_rgb_into_transparent(stock_rgba) if has_alpha else stock_rgba[..., :3]
    ref_rgb = (
        np.asarray(Image.fromarray(ref_rgb_u8, "RGB").resize((tw, th), Image.Resampling.LANCZOS), dtype=np.float32)
        / 255.0
    )
    ref_lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(ref_rgb))
    cand_lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(ai_rgb))

    scale_eff = max(1.0, max(tw / max(1, sw), th / max(1, sh)))
    if not tiling:
        # Non-tiling UV atlases (vehicles, props, characters) need mid-frequency folds, seams,
        # wood planks, and rivets preserved from the AI remaster while locking regional 2003
        # brightness and color palette.
        sigma_l = min(max(16.0, min(tw, th) * 0.025), max(16.0, min(tw, th) * 0.25))
        sigma_c = min(max(10.0, min(tw, th) * 0.015), max(10.0, min(tw, th) * 0.18))
        l_gain = 1.00
    else:
        sigma_l = min(max(6.0, scale_eff * 3.8), max(6.0, min(tw, th) * 0.25))
        sigma_c = min(max(4.0, scale_eff * 2.4), max(4.0, min(tw, th) * 0.18))
        l_gain = 1.05
    blur_mode = "wrap" if tiling else "nearest"

    ref_l_low = ndimage.gaussian_filter(ref_lab[..., 0], sigma=sigma_l, mode=blur_mode)
    cand_l_low = ndimage.gaussian_filter(cand_lab[..., 0], sigma=sigma_l, mode=blur_mode)
    out_L = np.clip(ref_l_low + (cand_lab[..., 0] - cand_l_low) * l_gain, 0.0, 1.0)

    ref_a_low = ndimage.gaussian_filter(ref_lab[..., 1], sigma=sigma_c, mode=blur_mode)
    cand_a_low = ndimage.gaussian_filter(cand_lab[..., 1], sigma=sigma_c, mode=blur_mode)
    ref_b_low = ndimage.gaussian_filter(ref_lab[..., 2], sigma=sigma_c, mode=blur_mode)
    cand_b_low = ndimage.gaussian_filter(cand_lab[..., 2], sigma=sigma_c, mode=blur_mode)
    out_a = ref_a_low + (cand_lab[..., 1] - cand_a_low) * 0.50
    out_b = ref_b_low + (cand_lab[..., 2] - cand_b_low) * 0.50

    out_lin = pipe.oklab_to_linear_rgb(np.stack((out_L, out_a, out_b), axis=-1))
    final_rgb = np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)

    # 4. Seamless edge crossfade (4px cosine blend) for tiling world textures to guarantee 0 seam
    if tiling and tw >= 64 and th >= 64:
        b = 4
        t = np.linspace(0.0, 1.0, b, dtype=np.float32)
        w_blend = 0.5 - 0.5 * np.cos(math.pi * t)
        arr = final_rgb.astype(np.float32)
        # Blend left/right edges symmetrically
        left = arr[:, :b]
        right = arr[:, -b:]
        avg_lr = 0.5 * (left + right[:, ::-1])
        arr[:, :b] = left * w_blend[None, :, None] + avg_lr * (1.0 - w_blend[None, :, None])
        arr[:, -b:] = right * w_blend[None, ::-1, None] + avg_lr[:, ::-1] * (1.0 - w_blend[None, ::-1, None])
        # Blend top/bottom edges symmetrically
        top = arr[:b, :]
        bot = arr[-b:, :]
        avg_tb = 0.5 * (top + bot[::-1, :])
        arr[:b, :] = top * w_blend[:, None, None] + avg_tb * (1.0 - w_blend[:, None, None])
        arr[-b:, :] = bot * w_blend[::-1, None, None] + avg_tb[::-1, :] * (1.0 - w_blend[::-1, None, None])
        final_rgb = np.clip(np.round(arr), 0, 255).astype(np.uint8)

    # 5. Alpha preservation + exact 0/255 pinning for cutout textures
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
        final_rgba = np.dstack((final_rgb, alpha_arr))
        final_hd_path = work_dir / "final_hd" / f"{stem}.png"
        final_hd_path.parent.mkdir(parents=True, exist_ok=True)
        Image.fromarray(final_rgba, "RGBA").save(final_hd_path, compress_level=4)
    else:
        final_rgba = np.dstack((final_rgb, np.full((th, tw), 255, dtype=np.uint8)))
        final_hd_path = work_dir / "final_hd" / f"{stem}.jpg"
        final_hd_path.parent.mkdir(parents=True, exist_ok=True)
        Image.fromarray(final_rgb, "RGB").save(final_hd_path, quality=94, subsampling=0)

    # 6. Paired PBR sidecars (_n, _orm, _h)
    pbr_paths: list[str] = []
    if it.get("pbr_eligible", False):
        profile = pipe.PROFILES.get(it["material_class"], pipe.PROFILES["generic"])
        n_rgb, orm_rgba, h_r8 = generate_pbr_sidecars_clean(
            final_rgba, profile, is_tiling=tiling, stem=stem
        )
        pbr_stem = work_dir / "pbr" / stem
        pbr_stem.parent.mkdir(parents=True, exist_ok=True)
        n_path = pbr_stem.with_name(f"{pbr_stem.name}_n.jpg")
        orm_path = pbr_stem.with_name(f"{pbr_stem.name}_orm.jpg")
        Image.fromarray(n_rgb, "RGB").save(n_path, quality=95, subsampling=0)
        Image.fromarray(orm_rgba[..., :3], "RGB").save(orm_path, quality=95, subsampling=0)
        pbr_paths = [str(n_path), str(orm_path)]
        if h_r8 is not None:
            h_path = pbr_stem.with_name(f"{pbr_stem.name}_h.jpg")
            Image.fromarray(h_r8, "L").save(h_path, quality=95)
            pbr_paths.append(str(h_path))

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

        if has_alpha:
            alpha_arr = np.asarray(
                stock_im.getchannel("A").resize((tw, th), Image.Resampling.LANCZOS), dtype=np.uint8
            ).copy()
            sa_nn = np.asarray(
                stock_im.getchannel("A").resize((tw, th), Image.Resampling.NEAREST), dtype=np.uint8
            )
            alpha_arr[sa_nn == 0] = 0
            alpha_arr[sa_nn == 255] = 255
            final_rgba = np.dstack((final_rgb, alpha_arr))
            final_hd_path = work_dir / "final_hd" / f"{stem}.png"
            final_hd_path.parent.mkdir(parents=True, exist_ok=True)
            Image.fromarray(final_rgba, "RGBA").save(final_hd_path, compress_level=4)
        else:
            final_rgba = np.dstack((final_rgb, np.full((th, tw), 255, dtype=np.uint8)))
            final_hd_path = work_dir / "final_hd" / f"{stem}.jpg"
            final_hd_path.parent.mkdir(parents=True, exist_ok=True)
            Image.fromarray(final_rgb, "RGB").save(final_hd_path, quality=94, subsampling=0)

        pbr_paths: list[str] = []
        if it.get("pbr_eligible", False):
            n_rgb, orm_rgba, h_r8 = generate_pbr_sidecars_clean(final_rgba, profile, is_tiling=tiling)
            pbr_stem = work_dir / "pbr" / stem
            pbr_stem.parent.mkdir(parents=True, exist_ok=True)
            n_path = pbr_stem.with_name(f"{pbr_stem.name}_n.jpg")
            orm_path = pbr_stem.with_name(f"{pbr_stem.name}_orm.jpg")
            Image.fromarray(n_rgb, "RGB").save(n_path, quality=95, subsampling=0)
            Image.fromarray(orm_rgba[..., :3], "RGB").save(orm_path, quality=95, subsampling=0)
            pbr_paths = [str(n_path), str(orm_path)]
            if h_r8 is not None:
                h_path = pbr_stem.with_name(f"{pbr_stem.name}_h.jpg")
                Image.fromarray(h_r8, "L").save(h_path, quality=95)
                pbr_paths.append(str(h_path))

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
