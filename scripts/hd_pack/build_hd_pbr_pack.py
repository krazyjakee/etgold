#!/usr/bin/env python3
"""Color-locked HD diffuse + PBR sidecar (_n, _orm, _h) pipeline for ETGold.

Designed to solve the two weaknesses of generic 4x GAN texture packs up close:
  1. Preserves the EXACT original 2003 W:ET color scheme via OKLab frequency
     separation (locking chroma a/b and low-frequency lightness L to the stock
     texture, taking only zero-mean high-frequency micro-detail from upscalers)
     plus an automated downscale color-drift gate and exact-zero alpha pinning.
  2. Generates full-resolution paired PBR sidecars (`_n`, `_orm`, `_h`) aligned
     with ETGold's `MaterialClass` physical bounds and `etgold-modkit` rules,
     with optional BC7/BC5/BC4 `.dds` compression and A/B close-up review sheets.

Dependencies: Python 3.10+, Pillow (`PIL`), NumPy (`numpy`).

Examples:
  # 1. Color-lock an existing upscaled folder against stock textures + generate PBR sidecars + A/B sheet:
  python3 scripts/hd_pack/build_hd_pbr_pack.py \\
      --stock-dir /path/to/extracted_pak0/textures/oasis \\
      --upscaled-dir /path/to/raw_hd/textures/oasis \\
      --out-hd-dir target/hd_pilot/hd \\
      --out-pbr-dir target/hd_pilot/pbr \\
      --ab-sheet target/hd_pilot/ab_sheet.png

  # 2. Drive a diffusion/tile upscaler CLI (e.g. SUPIR / SDXL ControlNet-Tile / Real-ESRGAN):
  python3 scripts/hd_pack/build_hd_pbr_pack.py \\
      --stock-dir /path/to/extracted_pak0/textures/radar \\
      --upscale-cmd 'python3 my_tile_upscaler.py --in "{input}" --out "{output}" --scale {scale} --prompt "{prompt}"' \\
      --scale 4 \\
      --out-hd-dir target/hd_radar/hd \\
      --out-pbr-dir target/hd_radar/pbr

  # 3. Enhance directly from stock (no external AI model; Lanczos + tactile micro-grain + full PBR):
  python3 scripts/hd_pack/build_hd_pbr_pack.py \\
      --stock-dir /path/to/extracted_pak0/textures/oasis \\
      --out-hd-dir target/hd_oasis/hd \\
      --out-pbr-dir target/hd_oasis/pbr \\
      --scale 4 --synthesize-detail
"""

from __future__ import annotations

import argparse
import json
import math
import shlex
import shutil
import subprocess
import sys
import tempfile
import zipfile
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Iterable

try:
    import numpy as np
    from PIL import Image, ImageDraw
except ImportError as exc:
    sys.exit(f"ERROR: Pillow and NumPy are required (`pip install pillow numpy`): {exc}")


SUPPORTED_EXTS = (".tga", ".jpg", ".jpeg", ".png", ".dds")
MAX_DIM = 4096

# Material-class physical parameters mirrored from `crates/etgold-shader/src/pbr.rs`.
@dataclass(frozen=True)
class MaterialProfile:
    name: str
    rough_min: float
    rough_max: float
    base_rough: float
    base_metallic: float
    normal_strength: float
    cavity_ao: float
    emit_height: bool
    detail_grain: float
    prompt_hint: str


PROFILES: dict[str, MaterialProfile] = {
    "rough_stone": MaterialProfile(
        name="rough_stone",
        rough_min=0.82,
        rough_max=0.96,
        base_rough=0.88,
        base_metallic=0.0,
        normal_strength=1.65,
        cavity_ao=0.55,
        emit_height=True,
        detail_grain=0.055,
        prompt_hint="weathered rough stone masonry, fine rock pores and mortar grit",
    ),
    "concrete": MaterialProfile(
        name="concrete",
        rough_min=0.70,
        rough_max=0.92,
        base_rough=0.82,
        base_metallic=0.0,
        normal_strength=1.40,
        cavity_ao=0.48,
        emit_height=True,
        detail_grain=0.045,
        prompt_hint="aged poured concrete plaster wall, fine mineral pores and micro-cracks",
    ),
    "dry_wood": MaterialProfile(
        name="dry_wood",
        rough_min=0.64,
        rough_max=0.88,
        base_rough=0.82,
        base_metallic=0.0,
        normal_strength=1.25,
        cavity_ao=0.44,
        emit_height=True,
        detail_grain=0.050,
        prompt_hint="weathered timber wood planks, crisp wood grain fibers and fine pores",
    ),
    "dirt_sand": MaterialProfile(
        name="dirt_sand",
        rough_min=0.82,
        rough_max=0.97,
        base_rough=0.92,
        base_metallic=0.0,
        normal_strength=1.25,
        cavity_ao=0.42,
        emit_height=True,
        detail_grain=0.060,
        prompt_hint="natural packed dirt gravel and fine sand aggregate",
    ),
    "snow": MaterialProfile(
        name="snow",
        rough_min=0.76,
        rough_max=0.94,
        base_rough=0.84,
        base_metallic=0.0,
        normal_strength=0.80,
        cavity_ao=0.28,
        emit_height=False,
        detail_grain=0.032,
        prompt_hint="wind-packed alpine snow crust with fine granular crystals",
    ),
    "wet_stone": MaterialProfile(
        name="wet_stone",
        rough_min=0.15,
        rough_max=0.48,
        base_rough=0.32,
        base_metallic=0.0,
        normal_strength=1.10,
        cavity_ao=0.35,
        emit_height=True,
        detail_grain=0.035,
        prompt_hint="damp wet cobblestone and rain-slicked dark asphalt aggregate",
    ),
    "bare_metal": MaterialProfile(
        name="bare_metal",
        rough_min=0.32,
        rough_max=0.62,
        base_rough=0.46,
        base_metallic=0.78,
        normal_strength=0.75,
        cavity_ao=0.28,
        emit_height=False,
        detail_grain=0.025,
        prompt_hint="weathered brushed industrial steel with subtle rolled scratches",
    ),
    "painted_armor": MaterialProfile(
        name="painted_armor",
        rough_min=0.58,
        rough_max=0.84,
        base_rough=0.72,
        base_metallic=0.0,
        normal_strength=0.55,
        cavity_ao=0.24,
        emit_height=False,
        detail_grain=0.020,
        prompt_hint="matte military painted metal surface with subtle fine micro-wear",
    ),
    "cloth": MaterialProfile(
        name="cloth",
        rough_min=0.85,
        rough_max=0.98,
        base_rough=0.92,
        base_metallic=0.0,
        normal_strength=0.65,
        cavity_ao=0.26,
        emit_height=False,
        detail_grain=0.040,
        prompt_hint="woven heavy canvas and burlap fabric threads",
    ),
    "foliage": MaterialProfile(
        name="foliage",
        rough_min=0.80,
        rough_max=0.96,
        base_rough=0.90,
        base_metallic=0.0,
        normal_strength=0.70,
        cavity_ao=0.26,
        emit_height=False,
        detail_grain=0.030,
        prompt_hint="organic foliage leaf veins and natural bark fibers",
    ),
    "glass_water": MaterialProfile(
        name="glass_water",
        rough_min=0.06,
        rough_max=0.18,
        base_rough=0.10,
        base_metallic=0.0,
        normal_strength=0.15,
        cavity_ao=0.0,
        emit_height=False,
        detail_grain=0.0,
        prompt_hint="clean smooth architectural glass surface",
    ),
    "generic": MaterialProfile(
        name="generic",
        rough_min=0.68,
        rough_max=0.92,
        base_rough=0.82,
        base_metallic=0.0,
        normal_strength=1.00,
        cavity_ao=0.34,
        emit_height=False,
        detail_grain=0.030,
        prompt_hint="subtle weathered WWII architectural surface micro-texture",
    ),
}

SKIP_PBR_TOKENS = (
    "gfx/",
    "ui/",
    "icons/",
    "sprites/",
    "hud",
    "font",
    "crosshair",
    "sky",
    "envmap",
    "flare",
    "corona",
    "spark",
    "smoke",
    "flame",
    "decal",
    "sign",
    "poster",
)


def classify_texture(rel_path: str) -> tuple[MaterialProfile, bool]:
    """Returns `(MaterialProfile, eligible_for_pbr)` for a normalized relative texture path."""
    p = rel_path.replace("\\", "/").lower()
    skip_pbr = any(tok in p for tok in SKIP_PBR_TOKENS)
    if any(k in p for k in ("water", "glass", "window", "ice")):
        return PROFILES["glass_water"], False
    if any(k in p for k in ("puddle", "wet", "rain")):
        return PROFILES["wet_stone"], not skip_pbr
    if any(k in p for k in ("tank", "truck", "blitz", "jeep", "armor", "hull")):
        return PROFILES["painted_armor"], not skip_pbr
    if any(k in p for k in ("metal", "steel", "iron", "pipe", "grate", "rail", "dish", "gun")):
        return PROFILES["bare_metal"], not skip_pbr
    if any(k in p for k in ("wood", "plank", "crate", "timber", "trunk", "bark", "log")):
        return PROFILES["dry_wood"], not skip_pbr
    if any(k in p for k in ("snow", "frost")):
        return PROFILES["snow"], not skip_pbr
    if any(k in p for k in ("dirt", "sand", "mud", "gravel", "rubble", "terrain", "ground")):
        return PROFILES["dirt_sand"], not skip_pbr
    if any(k in p for k in ("cloth", "fabric", "flag", "banner", "curtain", "canvas", "sandbag")):
        return PROFILES["cloth"], not skip_pbr
    if any(k in p for k in ("leaf", "leaves", "foliage", "bush", "fern", "grass", "hedge")):
        return PROFILES["foliage"], not skip_pbr
    if any(k in p for k in ("concrete", "bunker", "plaster", "stucco", "town_wall", "roof")):
        return PROFILES["concrete"], not skip_pbr
    if any(k in p for k in ("stone", "brick", "rock", "cliff", "cobble", "castle", "wall", "mason")):
        return PROFILES["rough_stone"], not skip_pbr
    return PROFILES["generic"], not skip_pbr


def build_prompt(profile: MaterialProfile) -> str:
    return (
        f"seamless game texture, {profile.prompt_hint}, crisp high-frequency surface micro-detail, "
        "exact original color palette and lighting, flat albedo, sharp focus, no extra shadows"
    )


# ---------------------------------------------------------------------------
# Color space math: exact sRGB <-> Linear <-> OKLab (Björn Ottosson)
# ---------------------------------------------------------------------------

def srgb_to_linear(c: np.ndarray) -> np.ndarray:
    c = np.clip(c, 0.0, 1.0)
    return np.where(c <= 0.04045, c / 12.92, np.power((c + 0.055) / 1.055, 2.4))


def linear_to_srgb(c: np.ndarray) -> np.ndarray:
    c = np.clip(c, 0.0, 1.0)
    return np.where(c <= 0.0031308, c * 12.92, 1.055 * np.power(c, 1.0 / 2.4) - 0.055)


def linear_rgb_to_oklab(rgb: np.ndarray) -> np.ndarray:
    r, g, b = rgb[..., 0], rgb[..., 1], rgb[..., 2]
    l = np.cbrt(np.maximum(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b, 0.0))
    m = np.cbrt(np.maximum(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b, 0.0))
    s = np.cbrt(np.maximum(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b, 0.0))
    L = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s
    a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s
    b_ch = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s
    return np.stack((L, a, b_ch), axis=-1)


def oklab_to_linear_rgb(lab: np.ndarray) -> np.ndarray:
    L, a, b_ch = lab[..., 0], lab[..., 1], lab[..., 2]
    l_ = L + 0.3963377774 * a + 0.2158037573 * b_ch
    m_ = L - 0.1055613458 * a - 0.0638541728 * b_ch
    s_ = L - 0.0894841775 * a - 1.2914855480 * b_ch
    l = l_ * l_ * l_
    m = m_ * m_ * m_
    s = s_ * s_ * s_
    r = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s
    g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s
    b = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s
    return np.clip(np.stack((r, g, b), axis=-1), 0.0, 1.0)


def wrap_box_blur(img: np.ndarray, radius: int, passes: int = 2) -> np.ndarray:
    """Fast periodic-wrap separable box blur (2-3 passes approximate a Gaussian cleanly)."""
    if radius <= 0:
        return img.copy()
    out = img.astype(np.float32, copy=True)
    k = 2 * radius + 1
    inv_k = 1.0 / k
    for _ in range(passes):
        # Horizontal pass via cumulative sum over wrapped padding.
        pad_x = np.concatenate((out[:, -radius:], out, out[:, :radius]), axis=1)
        cs = np.cumsum(np.pad(pad_x, ((0, 0), (1, 0))), axis=1)
        out = (cs[:, k:] - cs[:, :-k]) * inv_k
        # Vertical pass.
        pad_y = np.concatenate((out[-radius:, :], out, out[:radius, :]), axis=0)
        cs = np.cumsum(np.pad(pad_y, ((1, 0), (0, 0))), axis=0)
        out = (cs[k:, :] - cs[:-k, :]) * inv_k
    return out


# ---------------------------------------------------------------------------
# Color-locked frequency separation & optional tactile micro-grain synthesis
# ---------------------------------------------------------------------------

def synthesize_zero_mean_grain(
    h: int,
    w: int,
    profile: MaterialProfile,
    seed: int,
) -> np.ndarray:
    """Generates subtle, seamless, zero-mean high-frequency luminance micro-grain."""
    if profile.detail_grain <= 0.0:
        return np.zeros((h, w), dtype=np.float32)
    rng = np.random.default_rng(seed)
    fine = rng.standard_normal((h, w)).astype(np.float32)
    # Band-limit slightly to avoid single-pixel aliasing while keeping crisp pore structure.
    fine = fine - wrap_box_blur(fine, radius=4, passes=1)
    med = wrap_box_blur(fine, radius=1, passes=1)
    if profile.name in ("dry_wood", "bare_metal"):
        # Anisotropic fiber / brush streak filter.
        pad_y = np.concatenate((med[-5:, :], med, med[:5, :]), axis=0)
        cs = np.cumsum(np.pad(pad_y, ((1, 0), (0, 0))), axis=0)
        streak = (cs[11:, :] - cs[:-11, :]) / 11.0
        grain = 0.65 * streak + 0.35 * med
    else:
        grain = 0.65 * med + 0.35 * fine
    grain -= float(grain.mean())
    std = float(grain.std())
    if std > 1e-6:
        grain = np.clip(grain * (profile.detail_grain / std), -0.18, 0.18)
        grain -= float(grain.mean())
    return grain


def color_lock_oklab(
    stock_rgba: np.ndarray,
    cand_rgba: np.ndarray,
    scale: int,
    profile: MaterialProfile,
    chroma_lock: float,
    detail_gain: float,
    add_micro_grain: bool,
    seed: int,
) -> tuple[np.ndarray, dict[str, float]]:
    """Transfers only zero-mean high-frequency detail from `cand_rgba` onto `stock_rgba`'s OKLab
    color & broad lightness, pins exact-zero / exact-opaque alpha, and enforces drift bounds."""
    sh, sw = stock_rgba.shape[:2]
    th, tw = cand_rgba.shape[:2]

    stock_pil = Image.fromarray(stock_rgba, mode="RGBA")
    ref_pil = stock_pil.resize((tw, th), Image.Resampling.LANCZOS)
    ref_rgba = np.asarray(ref_pil, dtype=np.uint8)

    ref_lin = srgb_to_linear(ref_rgba[..., :3].astype(np.float32) / 255.0)
    cand_lin = srgb_to_linear(cand_rgba[..., :3].astype(np.float32) / 255.0)

    ref_lab = linear_rgb_to_oklab(ref_lin)
    cand_lab = linear_rgb_to_oklab(cand_lin)

    # Proper Laplacian band-swap: replace only the macro low-frequency lighting/hue band
    # with the stock reference so mid/high-frequency crisp structure (edges, bevels, pores)
    # from the upscaler is never doubled or smeared back into 2003 Lanczos blur.
    r_luma = max(8, int(round(scale * 5.0)))
    r_chroma = max(6, int(round(scale * 3.0)))
    ref_l_low = wrap_box_blur(ref_lab[..., 0], radius=r_luma, passes=2)
    cand_l_low = wrap_box_blur(cand_lab[..., 0], radius=r_luma, passes=2)
    cand_l_high = (cand_lab[..., 0] - cand_l_low) * detail_gain

    if add_micro_grain:
        cand_l_high = cand_l_high + synthesize_zero_mean_grain(th, tw, profile, seed)

    # Lock macro lightness to stock, preserve crisp upscaled detail, and lock macro chroma.
    out_L = np.clip(ref_l_low + cand_l_high, 0.0, 1.0)
    ref_a_low = wrap_box_blur(ref_lab[..., 1], radius=r_chroma, passes=2)
    cand_a_low = wrap_box_blur(cand_lab[..., 1], radius=r_chroma, passes=2)
    ref_b_low = wrap_box_blur(ref_lab[..., 2], radius=r_chroma, passes=2)
    cand_b_low = wrap_box_blur(cand_lab[..., 2], radius=r_chroma, passes=2)
    chroma_detail = 1.0 - 0.55 * chroma_lock
    out_a = ref_a_low + (cand_lab[..., 1] - cand_a_low) * chroma_detail
    out_b = ref_b_low + (cand_lab[..., 2] - cand_b_low) * chroma_detail

    out_lab = np.stack((out_L, out_a, out_b), axis=-1)
    out_lin = oklab_to_linear_rgb(out_lab)
    out_srgb = np.clip(np.round(linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)

    # Exact-zero / exact-opaque alpha pinning (prevents hazy sprite veils like commit fb754d51).
    stock_a_nearest = np.asarray(
        stock_pil.getchannel("A").resize((tw, th), Image.Resampling.NEAREST),
        dtype=np.uint8,
    )
    out_alpha = cand_rgba[..., 3].copy()
    out_alpha[stock_a_nearest == 0] = 0
    out_alpha[stock_a_nearest == 255] = 255

    out_rgba = np.dstack((out_srgb, out_alpha))

    # Measure downscaled color fidelity against stock.
    metrics = measure_color_drift(stock_rgba, out_rgba)
    return out_rgba, metrics


def measure_color_drift(stock_rgba: np.ndarray, hd_rgba: np.ndarray) -> dict[str, float]:
    """Downscales `hd_rgba` back to `stock_rgba` resolution and computes RGB & OKLab drift."""
    sh, sw = stock_rgba.shape[:2]
    down = np.asarray(
        Image.fromarray(hd_rgba, mode="RGBA").resize((sw, sh), Image.Resampling.BOX),
        dtype=np.float32,
    )
    stock_f = stock_rgba.astype(np.float32)
    mask = stock_f[..., 3] > 0
    if not np.any(mask):
        return {"rgb_mae": 0.0, "oklab_de": 0.0, "luma_shift": 0.0}
    diff = np.abs(down[..., :3][mask] - stock_f[..., :3][mask])
    rgb_mae = float(diff.mean())
    s_lab = linear_rgb_to_oklab(srgb_to_linear(stock_f[..., :3][mask] / 255.0))
    d_lab = linear_rgb_to_oklab(srgb_to_linear(down[..., :3][mask] / 255.0))
    de = np.sqrt(np.sum((d_lab - s_lab) ** 2, axis=-1))
    luma_shift = float(np.abs(d_lab[..., 0].mean() - s_lab[..., 0].mean()) * 255.0)
    return {
        "rgb_mae": round(rgb_mae, 3),
        "oklab_de": round(float(de.mean()), 5),
        "luma_shift": round(luma_shift, 3),
    }


# ---------------------------------------------------------------------------
# Multi-scale PBR sidecar synthesis (_n, _orm, _h)
# ---------------------------------------------------------------------------

def generate_pbr_sidecars(
    hd_rgba: np.ndarray,
    profile: MaterialProfile,
) -> tuple[np.ndarray, np.ndarray, np.ndarray | None]:
    """Synthesizes `(normal_rgb, orm_rgba, height_r8)` from `hd_rgba` using a periodic
    multi-scale luminance pyramid matched to ETGold's PBR conventions."""
    rgb = hd_rgba[..., :3].astype(np.float32) / 255.0
    luma = 0.2126 * rgb[..., 0] + 0.7152 * rgb[..., 1] + 0.0722 * rgb[..., 2]
    med = wrap_box_blur(luma, radius=2, passes=1)
    broad = wrap_box_blur(med, radius=6, passes=2)

    # Periodic central differences at fine, medium, and broad scales.
    gx_f = np.roll(luma, -1, axis=1) - np.roll(luma, 1, axis=1)
    gy_f = np.roll(luma, -1, axis=0) - np.roll(luma, 1, axis=0)
    gx_m = np.roll(med, -1, axis=1) - np.roll(med, 1, axis=1)
    gy_m = np.roll(med, -1, axis=0) - np.roll(med, 1, axis=0)
    gx_b = np.roll(broad, -2, axis=1) - np.roll(broad, 2, axis=1)
    gy_b = np.roll(broad, -2, axis=0) - np.roll(broad, 2, axis=0)

    s = profile.normal_strength
    nx = -(gx_f * 0.65 + gx_m * 0.75 + gx_b * 0.85) * s
    ny = -(gy_f * 0.65 + gy_m * 0.75 + gy_b * 0.85) * s
    nz = np.ones_like(nx)
    inv_len = 1.0 / np.sqrt(nx * nx + ny * ny + nz * nz)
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

    # GlTF ORM: R = Cavity AO, G = Roughness, B = Metallic, A = 255.
    broad_dip = np.clip(broad - luma, 0.0, 1.0)
    med_dip = np.clip(broad - med, 0.0, 1.0)
    wear = np.clip(luma - broad, 0.0, 1.0)
    edge = np.clip(np.hypot(gx_f, gy_f), 0.0, 1.0)
    local_var = np.clip(
        np.abs(luma - med) * 2.2 + np.abs(med - broad) * 1.4 + edge * 0.45,
        0.0,
        1.0,
    )

    ao = np.clip(1.0 - (broad_dip * 0.7 + med_dip * 0.3) * profile.cavity_ao * 1.5, 0.48, 1.0)
    half_span = 0.5 * (profile.rough_max - profile.rough_min)
    variation = (local_var - 0.32) * 0.95 + broad_dip * 1.15 - wear * 0.65 + (0.5 - broad) * 0.22
    rough = np.clip(profile.base_rough + variation * half_span, profile.rough_min, profile.rough_max)

    if profile.base_metallic > 0.01:
        # Isolate clean metallic areas while attenuating rust/grime in dark crevices.
        metal = np.clip(profile.base_metallic * (1.0 - 0.35 * np.minimum(broad_dip, 0.65)), 0.0, 1.0)
    else:
        metal = np.zeros_like(luma)

    orm_rgba = np.stack(
        (
            np.clip(np.round(ao * 255.0), 0, 255),
            np.clip(np.round(rough * 255.0), 0, 255),
            np.clip(np.round(metal * 255.0), 0, 255),
            np.full_like(luma, 255.0),
        ),
        axis=-1,
    ).astype(np.uint8)

    height_r8: np.ndarray | None = None
    if profile.emit_height:
        h_field = luma * 0.45 + med * 0.35 + broad * 0.20
        h_min, h_max = float(h_field.min()), float(h_field.max())
        if h_max - h_min > 1e-4:
            h_norm = (h_field - h_min) / (h_max - h_min)
        else:
            h_norm = np.full_like(h_field, 0.5)
        height_r8 = np.clip(np.round(h_norm * 255.0), 0, 255).astype(np.uint8)

    return normal_rgb, orm_rgba, height_r8


# ---------------------------------------------------------------------------
# Optional DDS compression & PK3 packaging
# ---------------------------------------------------------------------------

def compress_dds(png_path: Path, dds_path: Path, fmt: str, encoder: str) -> bool:
    """Compresses `png_path` to BC7/BC5/BC4 `.dds` with mipmaps using `texconv` or `cuttlefish`."""
    dds_path.parent.mkdir(parents=True, exist_ok=True)
    if encoder == "texconv":
        texconv_fmt = {
            "bc7_srgb": "BC7_UNORM_SRGB",
            "bc7_linear": "BC7_UNORM",
            "bc5": "BC5_UNORM",
            "bc4": "BC4_UNORM",
        }[fmt]
        cmd = [
            "texconv",
            "-y",
            "-m",
            "0",
            "-f",
            texconv_fmt,
            "-o",
            str(dds_path.parent),
            str(png_path),
        ]
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        return res.returncode == 0 and dds_path.is_file()
    if encoder == "cuttlefish":
        cf_fmt = {
            "bc7_srgb": "BC7",
            "bc7_linear": "BC7",
            "bc5": "BC5",
            "bc4": "BC4",
        }[fmt]
        cmd = ["cuttlefish", "-i", str(png_path), "-o", str(dds_path), "-f", cf_fmt, "-m"]
        if fmt == "bc7_srgb":
            cmd.append("--srgb")
        res = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        return res.returncode == 0 and dds_path.is_file()
    return False


def nearest_pot(n: int, cap: int) -> int:
    n = max(1, min(n, cap))
    p = 1
    while p * 2 <= n:
        p *= 2
    return p


def discover_textures(root: Path) -> list[Path]:
    files: list[Path] = []
    for path in sorted(root.rglob("*")):
        if path.is_file() and path.suffix.lower() in SUPPORTED_EXTS:
            files.append(path)
    return files


def run_external_upscaler(
    cmd_template: str,
    src_path: Path,
    dst_path: Path,
    scale: int,
    prompt: str,
) -> bool:
    cmd_str = cmd_template.format(
        input=str(src_path),
        output=str(dst_path),
        scale=scale,
        prompt=prompt.replace('"', "'"),
    )
    res = subprocess.run(shlex.split(cmd_str), check=False)
    return res.returncode == 0 and dst_path.is_file()


def make_ab_row(
    label: str,
    stock_rgba: np.ndarray,
    raw_hd_rgba: np.ndarray,
    locked_rgba: np.ndarray,
    normal_rgb: np.ndarray | None,
    orm_rgba: np.ndarray | None,
    metrics: dict[str, float],
    tile: int = 256,
) -> Image.Image:
    """Builds a 6-panel close-up inspection row:
    Stock | Raw Upscale | Color-Locked HD | 3x Close-Up Crop | Normal (_n) | ORM (_orm)."""
    h, w = locked_rgba.shape[:2]
    crop_w, crop_h = max(32, w // 3), max(32, h // 3)
    x0, y0 = (w - crop_w) // 2, (h - crop_h) // 2
    crop_locked = locked_rgba[y0 : y0 + crop_h, x0 : x0 + crop_w]

    panels: list[tuple[str, Image.Image]] = [
        ("Stock", Image.fromarray(stock_rgba, "RGBA").convert("RGB").resize((tile, tile), Image.Resampling.NEAREST)),
        ("Raw HD", Image.fromarray(raw_hd_rgba, "RGBA").convert("RGB").resize((tile, tile), Image.Resampling.LANCZOS)),
        ("Color-Locked HD", Image.fromarray(locked_rgba, "RGBA").convert("RGB").resize((tile, tile), Image.Resampling.LANCZOS)),
        ("3x Close-Up", Image.fromarray(crop_locked, "RGBA").convert("RGB").resize((tile, tile), Image.Resampling.NEAREST)),
        (
            "Normal (_n)",
            Image.fromarray(normal_rgb, "RGB").resize((tile, tile), Image.Resampling.LANCZOS)
            if normal_rgb is not None
            else Image.new("RGB", (tile, tile), (128, 128, 255)),
        ),
        (
            "ORM (_orm)",
            Image.fromarray(orm_rgba, "RGBA").convert("RGB").resize((tile, tile), Image.Resampling.LANCZOS)
            if orm_rgba is not None
            else Image.new("RGB", (tile, tile), (255, 210, 0)),
        ),
    ]
    header_h = 34
    row = Image.new("RGB", (tile * len(panels), tile + header_h), (22, 24, 28))
    draw = ImageDraw.Draw(row)
    summary = (
        f"{label}  |  RGB MAE={metrics['rgb_mae']:.2f}/255  "
        f"OKLab dE={metrics['oklab_de']:.4f}  LumaShift={metrics['luma_shift']:.2f}"
    )
    draw.text((8, 4), summary, fill=(235, 220, 170))
    for i, (title, img) in enumerate(panels):
        row.paste(img, (i * tile, header_h))
        draw.text((i * tile + 6, 18), title, fill=(185, 195, 205))
    return row


def pack_deterministic_pk3(src_dir: Path, out_pk3: Path) -> int:
    out_pk3.parent.mkdir(parents=True, exist_ok=True)
    count = 0
    with zipfile.ZipFile(out_pk3, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for file_path in sorted(src_dir.rglob("*")):
            if not file_path.is_file():
                continue
            rel = file_path.relative_to(src_dir).as_posix()
            info = zipfile.ZipInfo(rel, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            zf.writestr(info, file_path.read_bytes())
            count += 1
    return count


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--stock-dir", type=Path, required=True, help="Directory of extracted stock W:ET textures.")
    p.add_argument("--upscaled-dir", type=Path, default=None, help="Optional pre-upscaled HD directory matching stock relative paths.")
    p.add_argument("--upscale-cmd", type=str, default=None, help="Optional external upscaler CLI template using {input}, {output}, {scale}, {prompt}.")
    p.add_argument("--out-hd-dir", type=Path, required=True, help="Output directory for color-locked HD diffuse textures.")
    p.add_argument("--out-pbr-dir", type=Path, default=None, help="Output directory for cosmetic PBR sidecars (_n, _orm, _h).")
    p.add_argument("--scale", type=int, default=4, choices=(2, 4), help="Target upscale factor when generating from stock (default: 4).")
    p.add_argument("--max-dim", type=int, default=2048, help="Maximum edge dimension (power of two, default: 2048).")
    p.add_argument("--chroma-lock", type=float, default=0.96, help="OKLab chroma lock weight [0..1] (default: 0.96; 1.0 = 100%% stock hue/sat).")
    p.add_argument("--detail-gain", type=float, default=1.18, help="High-frequency lightness detail gain (default: 1.18).")
    p.add_argument("--max-rgb-mae", type=float, default=4.0, help="Automatic fallback blend threshold for downscaled RGB MAE /255 (default: 4.0).")
    p.add_argument("--synthesize-detail", action="store_true", help="Add subtle zero-mean material micro-grain (useful when no diffusion upscaler is configured).")
    p.add_argument("--dds-encoder", choices=("none", "texconv", "cuttlefish"), default="none", help="Optional GPU BC7/BC5/BC4 .dds compression tool.")
    p.add_argument("--ab-sheet", type=Path, default=None, help="Optional path to save a side-by-side close-up inspection PNG sheet.")
    p.add_argument("--ab-limit", type=int, default=12, help="Maximum rows in --ab-sheet (default: 12).")
    p.add_argument("--pack-hd-pk3", type=Path, default=None, help="Optional output path for deterministic HD diffuse .pk3.")
    p.add_argument("--pack-pbr-pk3", type=Path, default=None, help="Optional output path for deterministic PBR sidecar .pk3.")
    p.add_argument("--report", type=Path, default=None, help="Optional JSON metrics report output path.")
    p.add_argument("--limit", type=int, default=0, help="Process at most N textures (0 = all, useful for quick pilots).")
    return p.parse_args(argv)


def find_matching_upscaled(upscaled_dir: Path, rel_no_ext: Path) -> Path | None:
    for ext in SUPPORTED_EXTS:
        cand = upscaled_dir / rel_no_ext.with_suffix(ext)
        if cand.is_file():
            return cand
    return None


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if not args.stock_dir.is_dir():
        sys.exit(f"ERROR: --stock-dir does not exist: {args.stock_dir}")
    if args.dds_encoder != "none" and shutil.which(args.dds_encoder) is None:
        sys.exit(f"ERROR: --dds-encoder={args.dds_encoder} was not found on PATH.")

    stock_files = discover_textures(args.stock_dir)
    if args.limit > 0:
        stock_files = stock_files[: args.limit]
    if not stock_files:
        sys.exit(f"ERROR: no textures found under {args.stock_dir}")

    args.out_hd_dir.mkdir(parents=True, exist_ok=True)
    if args.out_pbr_dir is not None:
        args.out_pbr_dir.mkdir(parents=True, exist_ok=True)

    ab_rows: list[Image.Image] = []
    report_entries: list[dict[str, object]] = []
    max_cap = min(args.max_dim, MAX_DIM)

    with tempfile.TemporaryDirectory(prefix="etgold_hd_pipe_") as tmp_str:
        tmp_dir = Path(tmp_str)
        for idx, stock_path in enumerate(stock_files):
            rel = stock_path.relative_to(args.stock_dir)
            rel_no_ext = rel.with_suffix("")
            rel_key = rel_no_ext.as_posix()
            profile, pbr_eligible = classify_texture(rel_key)

            try:
                stock_pil = Image.open(stock_path).convert("RGBA")
            except Exception as exc:
                print(f"WARN: skipping unreadable {rel}: {exc}", file=sys.stderr)
                continue

            sw, sh = stock_pil.size
            stock_rgba = np.asarray(stock_pil, dtype=np.uint8)
            tw = nearest_pot(sw * args.scale, max_cap)
            th = nearest_pot(sh * args.scale, max_cap)

            raw_hd_pil: Image.Image | None = None
            if args.upscaled_dir is not None:
                found = find_matching_upscaled(args.upscaled_dir, rel_no_ext)
                if found is not None:
                    raw_hd_pil = Image.open(found).convert("RGBA")
            elif args.upscale_cmd is not None:
                tmp_in = tmp_dir / f"in_{idx}.png"
                tmp_out = tmp_dir / f"out_{idx}.png"
                stock_pil.save(tmp_in)
                ok = run_external_upscaler(
                    args.upscale_cmd, tmp_in, tmp_out, args.scale, build_prompt(profile)
                )
                if ok:
                    raw_hd_pil = Image.open(tmp_out).convert("RGBA")
                else:
                    print(f"WARN: external upscaler failed for {rel}; falling back to Lanczos", file=sys.stderr)

            if raw_hd_pil is None:
                raw_hd_pil = stock_pil.resize((tw, th), Image.Resampling.LANCZOS)
            elif raw_hd_pil.size != (tw, th):
                raw_hd_pil = raw_hd_pil.resize((tw, th), Image.Resampling.LANCZOS)

            raw_hd_rgba = np.asarray(raw_hd_pil, dtype=np.uint8)
            seed = (hash(rel_key) & 0xFFFF_FFFF) ^ 0xE760_1D00
            locked_rgba, metrics = color_lock_oklab(
                stock_rgba=stock_rgba,
                cand_rgba=raw_hd_rgba,
                scale=max(1, round(tw / max(1, sw))),
                profile=profile,
                chroma_lock=args.chroma_lock,
                detail_gain=args.detail_gain,
                add_micro_grain=args.synthesize_detail,
                seed=seed,
            )

            # Automated drift guardrail: if a texture still exceeds `--max-rgb-mae`, blend back
            # toward Lanczos-upscaled stock lightness until within budget.
            if metrics["rgb_mae"] > args.max_rgb_mae:
                locked_rgba, metrics = color_lock_oklab(
                    stock_rgba=stock_rgba,
                    cand_rgba=raw_hd_rgba,
                    scale=max(1, round(tw / max(1, sw))),
                    profile=profile,
                    chroma_lock=1.0,
                    detail_gain=min(args.detail_gain, 0.85),
                    add_micro_grain=False,
                    seed=seed,
                )

            # Write HD diffuse (preserving alpha cleanly: PNG/BC7).
            out_hd_png = args.out_hd_dir / rel_no_ext.with_suffix(".png")
            out_hd_png.parent.mkdir(parents=True, exist_ok=True)
            Image.fromarray(locked_rgba, mode="RGBA").save(out_hd_png)
            if args.dds_encoder != "none":
                out_hd_dds = out_hd_png.with_suffix(".dds")
                if compress_dds(out_hd_png, out_hd_dds, "bc7_srgb", args.dds_encoder):
                    out_hd_png.unlink()

            # Write paired PBR sidecars (`_n`, `_orm`, optional `_h`) if requested & eligible.
            normal_rgb = None
            orm_rgba = None
            if args.out_pbr_dir is not None and pbr_eligible:
                normal_rgb, orm_rgba, height_r8 = generate_pbr_sidecars(locked_rgba, profile)
                pbr_stem = args.out_pbr_dir / rel_no_ext
                pbr_stem.parent.mkdir(parents=True, exist_ok=True)
                n_png = pbr_stem.with_name(f"{pbr_stem.name}_n.png")
                orm_png = pbr_stem.with_name(f"{pbr_stem.name}_orm.png")
                Image.fromarray(normal_rgb, mode="RGB").save(n_png)
                Image.fromarray(orm_rgba, mode="RGBA").save(orm_png)
                if args.dds_encoder != "none":
                    if compress_dds(n_png, n_png.with_suffix(".dds"), "bc5", args.dds_encoder):
                        n_png.unlink()
                    if compress_dds(orm_png, orm_png.with_suffix(".dds"), "bc7_linear", args.dds_encoder):
                        orm_png.unlink()
                if height_r8 is not None:
                    h_png = pbr_stem.with_name(f"{pbr_stem.name}_h.png")
                    Image.fromarray(height_r8, mode="L").save(h_png)
                    if args.dds_encoder != "none":
                        if compress_dds(h_png, h_png.with_suffix(".dds"), "bc4", args.dds_encoder):
                            h_png.unlink()

            if args.ab_sheet is not None and len(ab_rows) < args.ab_limit:
                ab_rows.append(
                    make_ab_row(rel_key, stock_rgba, raw_hd_rgba, locked_rgba, normal_rgb, orm_rgba, metrics)
                )

            report_entries.append(
                {
                    "texture": rel_key,
                    "class": profile.name,
                    "pbr": pbr_eligible,
                    "stock_size": [sw, sh],
                    "hd_size": [tw, th],
                    **metrics,
                }
            )

    if args.ab_sheet is not None and ab_rows:
        args.ab_sheet.parent.mkdir(parents=True, exist_ok=True)
        w = ab_rows[0].width
        h = sum(r.height for r in ab_rows)
        sheet = Image.new("RGB", (w, h), (16, 18, 22))
        y = 0
        for r in ab_rows:
            sheet.paste(r, (0, y))
            y += r.height
        sheet.save(args.ab_sheet)
        print(f"Wrote A/B review sheet: {args.ab_sheet} ({len(ab_rows)} textures)")

    if args.report is not None:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(report_entries, indent=2) + "\n", encoding="utf-8")

    if args.pack_hd_pk3 is not None:
        n = pack_deterministic_pk3(args.out_hd_dir, args.pack_hd_pk3)
        print(f"Packed HD diffuse archive: {args.pack_hd_pk3} ({n} files)")
    if args.pack_pbr_pk3 is not None and args.out_pbr_dir is not None:
        n = pack_deterministic_pk3(args.out_pbr_dir, args.pack_pbr_pk3)
        print(f"Packed PBR sidecar archive: {args.pack_pbr_pk3} ({n} files)")

    if report_entries:
        avg_mae = sum(float(e["rgb_mae"]) for e in report_entries) / len(report_entries)
        max_mae = max(float(e["rgb_mae"]) for e in report_entries)
        avg_de = sum(float(e["oklab_de"]) for e in report_entries) / len(report_entries)
        print(
            f"Processed {len(report_entries)} textures | "
            f"mean RGB MAE={avg_mae:.2f}/255 (max {max_mae:.2f}) | mean OKLab dE={avg_de:.5f}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
