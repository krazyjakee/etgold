"""Image conditioning, tile stitching and final texture output for the HD rebuild queue."""

from __future__ import annotations

import math
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image
from scipy import ndimage

import build_hd_pbr_pack as pipe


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


def _condition_rgb(
    stock_rgba: np.ndarray, is_jpeg: bool, has_alpha: bool, is_tiling: bool,
    width: int, height: int, sharpness: float,
) -> np.ndarray:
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

    lab_clean = np.stack((L_enh, a_clean, b_clean), axis=-1)
    if (width, height) != (sw, sh):
        lab_pre = catmull_rom_resize(lab_clean, height, width)
    else:
        lab_pre = lab_clean

    L_pre = cas_sharpen_luma(np.clip(lab_pre[..., 0], 0.0, 1.0), sharpness=sharpness)
    L_pre = np.clip(L_pre + (L.mean() - L_pre.mean()), 0.0, 1.0)
    out_lin = pipe.oklab_to_linear_rgb(np.stack((L_pre, lab_pre[..., 1], lab_pre[..., 2]), axis=-1))
    return np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)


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
    # 2x Catmull-Rom pre-scale (capped at 512 on the larger edge before square packing).
    scale_pre = 2 if max(sw, sh) <= 256 else 1
    pw, ph = sw * scale_pre, sh * scale_pre
    pre_u8 = _condition_rgb(stock_rgba, is_jpeg, has_alpha, is_tiling, pw, ph, 0.60)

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
    # Preserve exact aspect ratio of target
    if tw >= th:
        pre_full_w = min(tw, 1024)
        pre_full_h = max(1, int(round(pre_full_w * th / tw)))
    else:
        pre_full_h = min(th, 1024)
        pre_full_w = max(1, int(round(pre_full_h * tw / th)))
    full_pre_u8 = _condition_rgb(stock_rgba, is_jpeg, has_alpha, False, pre_full_w, pre_full_h, 0.55)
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


def color_lock_remaster(
    stock_rgba: np.ndarray, ai_rgb: np.ndarray, has_alpha: bool, tiling: bool,
) -> np.ndarray:
    """Keep the stock palette with wrap boundaries for seamless tiles and edge padding for UVs."""
    sh, sw = stock_rgba.shape[:2]
    th, tw = ai_rgb.shape[:2]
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

    # Seamless edge crossfade (4px cosine blend) for tiling world textures to guarantee 0 seam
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
    return final_rgb


def procedural_upscale(item: dict[str, Any], stock_rgba: np.ndarray, has_alpha: bool) -> np.ndarray:
    tw, th = int(item["target_size"][0]), int(item["target_size"][1])
    stem = item["stem"]
    profile = pipe.PROFILES.get(item["material_class"], pipe.PROFILES["generic"])

    rgb_u8 = dilate_rgb_into_transparent(stock_rgba) if has_alpha else stock_rgba[..., :3]
    lab = pipe.linear_rgb_to_oklab(pipe.srgb_to_linear(rgb_u8.astype(np.float32) / 255.0))
    L, a, b = lab[..., 0], lab[..., 1], lab[..., 2]
    if item.get("is_jpeg", False):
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
    return np.clip(np.round(pipe.linear_to_srgb(out_lin) * 255.0), 0, 255).astype(np.uint8)



def save_texture(
    work_dir: Path, item: dict[str, Any], stock_im: Image.Image, final_rgb: np.ndarray,
    has_alpha: bool, *, pbr_stem_hint: str = "",
) -> tuple[Path, list[str], dict[str, float]]:
    """Only AI remasters use the per-atlas material hints for sidecar synthesis."""
    stem = item["stem"]
    th, tw = final_rgb.shape[:2]
    # Pin cutout alpha at fully transparent and opaque source pixels.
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

    pbr_paths: list[str] = []
    if item.get("pbr_eligible", False):
        profile = pipe.PROFILES.get(item["material_class"], pipe.PROFILES["generic"])
        n_rgb, orm_rgba, h_r8 = generate_pbr_sidecars_clean(
            final_rgba, profile, is_tiling=bool(item["is_tiling"]), stem=pbr_stem_hint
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

    metrics = pipe.measure_color_drift(np.asarray(stock_im, dtype=np.uint8), final_rgba)
    lanc_hf = hf_laplacian_std(stock_im.convert("RGB").resize((tw, th), Image.Resampling.LANCZOS))
    final_hf = hf_laplacian_std(Image.fromarray(final_rgb, "RGB"))
    metrics["hf_ratio"] = round(final_hf / max(lanc_hf, 1e-4), 2)
    return final_hd_path, pbr_paths, metrics
