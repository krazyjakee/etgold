"""Linear-RGB-correct multi-scale PBR sidecar synthesis (`_n`, `_orm`, `_h`)."""

from __future__ import annotations

from pathlib import Path

import numpy as np
from PIL import Image
from scipy import ndimage

import build_hd_pbr_pack as pipe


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


def write_pbr_sidecars(
    work_dir: Path,
    stem: str,
    final_rgba: np.ndarray,
    profile: pipe.MaterialProfile,
    is_tiling: bool,
    sidecar_stem: str = "",
) -> list[str]:
    """Synthesize and save `_n.jpg`, `_orm.jpg`, and optional `_h.jpg` under `<work_dir>/pbr/`."""
    n_rgb, orm_rgba, h_r8 = generate_pbr_sidecars_clean(
        final_rgba, profile, is_tiling=is_tiling, stem=sidecar_stem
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
    return pbr_paths
