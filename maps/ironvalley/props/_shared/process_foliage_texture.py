#!/usr/bin/env python3
"""Process chroma-magenta (#FF00FF) raw foliage cards into mip-safe RGBA PBR sets.

Produces power-of-two (default 512x512) 100% original foliage texture sets:
- `<stem>_albedo.png` — RGBA sRGB with despilled foreground, crisp alpha matte, and
  multi-pass foreground RGB dilation into transparent pixels (zero mipmap fringes).
- `<stem>_n.png`      — RGB linear OpenGL tangent-space normal map (+X right, +Y up, +Z out).
- `<stem>_orm.png`    — RGB linear packed glTF ORM (R=AO, G=Roughness, B=Metallic=0).

Usage:
    python3 maps/ironvalley/props/_shared/process_foliage_texture.py \
      --input /path/to/raw.jpg \
      --out-dir maps/ironvalley/props/_shared/textures \
      --stem spruce_bough --size 512 --roughness 0.84
"""

from __future__ import annotations

import argparse
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter


def _box_blur(arr: np.ndarray, radius: int) -> np.ndarray:
    """Fast separable box blur via PIL for 2D float32 arrays in [0, 1]."""
    img = Image.fromarray(np.clip(arr * 255.0, 0, 255).astype(np.uint8), mode="L")
    img = img.filter(ImageFilter.GaussianBlur(radius=radius))
    return np.asarray(img, dtype=np.float32) / 255.0


def _dilate_rgb(rgb: np.ndarray, mask: np.ndarray, passes: int = 28) -> np.ndarray:
    """Flood-fill valid foreground RGB outward into transparent pixels so mipmaps never halo."""
    out = rgb.copy()
    valid = mask.copy()
    for _ in range(passes):
        if bool(valid.all()):
            break
        acc = np.zeros_like(out)
        cnt = np.zeros(valid.shape, dtype=np.float32)
        for dy in (-1, 0, 1):
            for dx in (-1, 0, 1):
                if dx == 0 and dy == 0:
                    continue
                v_s = np.roll(np.roll(valid, dy, axis=0), dx, axis=1)
                c_s = np.roll(np.roll(out, dy, axis=0), dx, axis=1)
                # Prevent wrap-around bleeding across opposite image borders
                if dy == 1:
                    v_s[0, :] = False
                elif dy == -1:
                    v_s[-1, :] = False
                if dx == 1:
                    v_s[:, 0] = False
                elif dx == -1:
                    v_s[:, -1] = False
                w = v_s.astype(np.float32)
                acc += c_s * w[..., None]
                cnt += w
        fill = (~valid) & (cnt > 0.0)
        if not bool(fill.any()):
            break
        out[fill] = acc[fill] / cnt[fill][..., None]
        valid[fill] = True
    # Fill any remaining untouched corners with average foreground color
    if not bool(valid.all()) and bool(valid.any()):
        mean_col = out[valid].mean(axis=0)
        out[~valid] = mean_col
    return out


def chroma_key_foliage(
    raw_img: Image.Image,
    *,
    size: int = 512,
    key_lo: float = 0.05,
    key_hi: float = 0.42,
    alpha_boost: float = 1.08,
    sat_scale: float = 1.0,
    val_scale: float = 1.0,
) -> tuple[np.ndarray, np.ndarray]:
    """Extract clean despilled RGB + alpha in [0, 1] at `size x size` from a #FF00FF card."""
    # Work at native resolution first so thin needles despill cleanly before downsampling
    arr = np.asarray(raw_img.convert("RGB"), dtype=np.float32) / 255.0
    r, g, b = arr[..., 0], arr[..., 1], arr[..., 2]

    # Magenta score: pure #FF00FF -> 1.0; green leaves & brown stems -> negative
    magenta = np.minimum(r, b) - g
    alpha = np.clip((key_hi - magenta) / max(key_hi - key_lo, 1e-4), 0.0, 1.0)
    # Clean residual near-zero noise in the background
    alpha = np.where(alpha < 0.06, 0.0, alpha)

    # Un-mix magenta background from semi-transparent edge pixels:
    # C_obs = alpha * C_fg + (1 - alpha) * (1, 0, 1)
    safe_a = np.maximum(alpha, 0.22)
    r_fg = np.clip((r - (1.0 - alpha)) / safe_a, 0.0, 1.0)
    g_fg = np.clip(g / safe_a, 0.0, 1.0)
    b_fg = np.clip((b - (1.0 - alpha)) / safe_a, 0.0, 1.0)

    # Hard magenta despill on all edge pixels: natural leaves/bark never have both R and B
    # significantly higher than G simultaneously (that's pure magenta JPEG ringing).
    spill = np.maximum(0.0, np.minimum(r_fg, b_fg) - g_fg * 0.92)
    r_fg = np.clip(r_fg - spill * 0.95, 0.0, 1.0)
    b_fg = np.clip(b_fg - spill * 1.15, 0.0, 1.0)

    rgb = np.stack([r_fg, g_fg, b_fg], axis=-1)

    # Optional subtle grading to sit naturally in Iron Valley's temperate palette
    if sat_scale != 1.0 or val_scale != 1.0:
        lum = 0.2126 * rgb[..., 0] + 0.7152 * rgb[..., 1] + 0.0722 * rgb[..., 2]
        rgb = lum[..., None] + (rgb - lum[..., None]) * sat_scale
        rgb = np.clip(rgb * val_scale, 0.0, 1.0)

    # Dilate solid foreground pixels BEFORE downsampling so Lanczos filter never pulls in magenta
    solid_mask = alpha >= 0.45
    rgb_dilated = _dilate_rgb(rgb, solid_mask, passes=32)

    # Downsample RGB and alpha separately (prevents transparent background from darkening edges)
    rgb_u8 = Image.fromarray(np.clip(rgb_dilated * 255.0, 0, 255).astype(np.uint8), mode="RGB")
    a_u8 = Image.fromarray(np.clip(alpha * 255.0, 0, 255).astype(np.uint8), mode="L")
    if rgb_u8.size != (size, size):
        rgb_u8 = rgb_u8.resize((size, size), Image.Resampling.LANCZOS)
        a_u8 = a_u8.resize((size, size), Image.Resampling.LANCZOS)

    rgb_out = np.asarray(rgb_u8, dtype=np.float32) / 255.0
    a_out = np.asarray(a_u8, dtype=np.float32) / 255.0

    # Gentle alpha coverage boost preserves crisp needle/leaf silhouettes under alpha-mask mips
    if alpha_boost != 1.0:
        a_out = np.clip(a_out * alpha_boost, 0.0, 1.0)
    a_out = np.where(a_out < 0.03, 0.0, a_out)

    # Re-dilate at final resolution for guaranteed 100% clean mipmap borders
    rgb_out = _dilate_rgb(rgb_out, a_out >= 0.38, passes=32)
    return rgb_out, a_out


def build_normal_and_orm(
    rgb: np.ndarray,
    alpha: np.ndarray,
    *,
    normal_strength: float = 1.25,
    base_roughness: float = 0.84,
) -> tuple[Image.Image, Image.Image]:
    """Build OpenGL tangent-space normal map (+X right, +Y up, +Z out) and packed ORM."""
    h_size, w_size = alpha.shape
    lum = 0.299 * rgb[..., 0] + 0.587 * rgb[..., 1] + 0.114 * rgb[..., 2]

    # Subtle macro pillow across the bough card + fine leaf/needle luminance relief
    yy, xx = np.mgrid[0:h_size, 0:w_size].astype(np.float32)
    u = xx / max(w_size - 1, 1) * 2.0 - 1.0
    v = 1.0 - yy / max(h_size - 1, 1)  # 0 at bottom stem, 1 at top tip
    # Smooth micro-relief height (suppress high-frequency pixel noise so video never shimmers)
    fine = _box_blur(lum, radius=1)
    med = _box_blur(lum, radius=4)
    height = 0.65 * fine + 0.35 * med

    # Central difference gradients (clamp at borders, OpenGL +Y up means dy = top - bottom)
    dx = np.zeros_like(height)
    dy = np.zeros_like(height)
    dx[:, 1:-1] = (height[:, 2:] - height[:, :-2]) * 0.5
    dy[1:-1, :] = (height[:-2, :] - height[2:, :]) * 0.5

    # Dampen gradients outside alpha silhouette so normal map stays flat in transparent margins
    a_mask = _box_blur((alpha > 0.25).astype(np.float32), radius=2)
    nx = -dx * normal_strength * 3.5 * a_mask
    ny = -dy * normal_strength * 3.5 * a_mask
    nz = np.ones_like(height)
    inv_len = 1.0 / np.sqrt(nx * nx + ny * ny + nz * nz)
    n_rgb = np.stack(
        [
            np.clip((nx * inv_len) * 0.5 + 0.5, 0.0, 1.0),
            np.clip((ny * inv_len) * 0.5 + 0.5, 0.0, 1.0),
            np.clip((nz * inv_len) * 0.5 + 0.5, 0.0, 1.0),
        ],
        axis=-1,
    )
    normal_img = Image.fromarray(np.clip(n_rgb * 255.0, 0, 255).astype(np.uint8), mode="RGB")

    # Packed ORM:
    # R = AO: gentle base/interior depth (0.76..1.0) + subtle local leaf cavity
    radial_r = np.sqrt((u * 0.85) ** 2 + ((v - 0.38) * 1.15) ** 2)
    macro_ao = np.clip(0.78 + 0.22 * np.clip(radial_r / 0.85, 0.0, 1.0), 0.74, 1.0)
    local_ao = np.clip(0.86 + 0.28 * (fine - med + 0.5), 0.78, 1.0)
    ao = np.clip(macro_ao * local_ao, 0.68, 1.0)

    # G = Roughness: matte organic foliage (slightly higher on dark crevices/woody stems)
    rough = np.clip(base_roughness + (0.5 - fine) * 0.14, 0.72, 0.94)
    # B = Metallic: strictly dielectric
    metal = np.zeros_like(rough)

    orm_rgb = np.stack([ao, rough, metal], axis=-1)
    orm_img = Image.fromarray(np.clip(orm_rgb * 255.0, 0, 255).astype(np.uint8), mode="RGB")
    return normal_img, orm_img


def make_audit_sheet(albedo_img: Image.Image, normal_img: Image.Image, orm_img: Image.Image, out_path: Path) -> None:
    """Write a 2x2 verification sheet: checker cutout, sky cutout, normal map, ORM map."""
    w, h = albedo_img.size
    # Panel 1: magenta/dark checker to catch any residual fringe or clipping
    yy, xx = np.mgrid[0:h, 0:w]
    chk = ((xx // 16) + (yy // 16)) % 2
    bg_chk = np.where(chk[..., None] == 0, [58, 62, 68], [92, 96, 102]).astype(np.uint8)
    bg_sky = np.full((h, w, 3), [168, 186, 204], dtype=np.uint8)

    rgba = np.asarray(albedo_img, dtype=np.float32) / 255.0
    a = rgba[..., 3:4]
    # Show hard alpha-mask (>= 0.5) over sky so we see exact in-game cutout silhouette!
    a_mask = (a >= 0.5).astype(np.float32)
    comp_chk = np.clip(rgba[..., :3] * a + (bg_chk / 255.0) * (1.0 - a), 0, 1)
    comp_sky = np.clip(rgba[..., :3] * a_mask + (bg_sky / 255.0) * (1.0 - a_mask), 0, 1)

    sheet = Image.new("RGB", (w * 2, h * 2))
    sheet.paste(Image.fromarray((comp_chk * 255).astype(np.uint8)), (0, 0))
    sheet.paste(Image.fromarray((comp_sky * 255).astype(np.uint8)), (w, 0))
    sheet.paste(normal_img, (0, h))
    sheet.paste(orm_img, (w, h))
    out_path.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(out_path)


def main() -> None:
    p = argparse.ArgumentParser()
    p.add_argument("--input", required=True)
    p.add_argument("--out-dir", required=True)
    p.add_argument("--stem", required=True)
    p.add_argument("--size", type=int, default=512)
    p.add_argument("--key-lo", type=float, default=0.05)
    p.add_argument("--key-hi", type=float, default=0.42)
    p.add_argument("--alpha-boost", type=float, default=1.08)
    p.add_argument("--sat-scale", type=float, default=1.0)
    p.add_argument("--val-scale", type=float, default=1.0)
    p.add_argument("--roughness", type=float, default=0.84)
    p.add_argument("--normal-strength", type=float, default=1.25)
    p.add_argument("--audit-out", default=None)
    args = p.parse_args()

    raw = Image.open(args.input)
    rgb, alpha = chroma_key_foliage(
        raw,
        size=args.size,
        key_lo=args.key_lo,
        key_hi=args.key_hi,
        alpha_boost=args.alpha_boost,
        sat_scale=args.sat_scale,
        val_scale=args.val_scale,
    )

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    rgba_u8 = np.concatenate(
        [np.clip(rgb * 255.0, 0, 255).astype(np.uint8), np.clip(alpha * 255.0, 0, 255).astype(np.uint8)[..., None]],
        axis=-1,
    )
    albedo_img = Image.fromarray(rgba_u8, mode="RGBA")
    normal_img, orm_img = build_normal_and_orm(
        rgb,
        alpha,
        normal_strength=args.normal_strength,
        base_roughness=args.roughness,
    )

    albedo_path = out_dir / f"{args.stem}_albedo.png"
    normal_path = out_dir / f"{args.stem}_n.png"
    orm_path = out_dir / f"{args.stem}_orm.png"

    albedo_img.save(albedo_path, optimize=True)
    normal_img.save(normal_path, optimize=True)
    orm_img.save(orm_path, optimize=True)

    # Stats for manifest & palette check
    opaque = alpha >= 0.5
    coverage = float(opaque.mean())
    avg_srgb = rgb[opaque].mean(axis=0).tolist() if bool(opaque.any()) else [0.2, 0.25, 0.15]
    border_top = float((alpha[0, :] >= 0.5).mean())
    border_left = float((alpha[:, 0] >= 0.5).mean())
    border_right = float((alpha[:, -1] >= 0.5).mean())
    border_bot = float((alpha[-1, :] >= 0.5).mean())

    print(
        f"{args.stem}: size={args.size} coverage={coverage:.3f} "
        f"avg_srgb=[{avg_srgb[0]:.4f}, {avg_srgb[1]:.4f}, {avg_srgb[2]:.4f}] "
        f"borders(T/L/R/B)=({border_top:.3f}/{border_left:.3f}/{border_right:.3f}/{border_bot:.3f}) "
        f"bytes=(albedo={albedo_path.stat().st_size}, n={normal_path.stat().st_size}, orm={orm_path.stat().st_size})"
    )

    if args.audit_out:
        make_audit_sheet(albedo_img, normal_img, orm_img, Path(args.audit_out))


if __name__ == "__main__":
    main()
