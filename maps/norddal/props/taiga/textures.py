"""Generate original winter-night palette textures for Norddal's Nordic Taiga Vegetation Kit."""

from pathlib import Path
import numpy as np
from PIL import Image
from scipy.ndimage import gaussian_filter

TEX_DIR = Path(__file__).resolve().parent / "textures"


def between(a_hex, b_hex, t):
    lo = np.array(list(bytes.fromhex(a_hex)), dtype=np.float64)
    hi = np.array(list(bytes.fromhex(b_hex)), dtype=np.float64)
    return lo + np.clip(t, 0.0, 1.0)[..., None] * (hi - lo)


def save_tex(name, arr):
    Image.fromarray(np.clip(np.rint(arr), 0, 255).astype("uint8")).save(TEX_DIR / f"{name}.png")


def generate():
    TEX_DIR.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(19400414)
    size = 128

    def fnoise(sigma):
        n = gaussian_filter(rng.standard_normal((size, size)), sigma, mode="wrap")
        return (n - n.mean()) / max(n.std(), 1e-6)

    # All sRGB targets from maps/norddal/PALETTE.md.
    save_tex("spruce_bark", between("423931", "685947", 0.52 + 0.17 * fnoise((8, 1.5)) + 0.09 * fnoise(1.0)))
    save_tex("pine_bark", between("56392a", "8c6144", 0.50 + 0.16 * fnoise((9, 1.6)) + 0.09 * fnoise(1.0)))

    birch_base = between("929496", "c6c8c7", 0.55 + 0.14 * fnoise((4, 1.8)) + 0.08 * fnoise(1.0))
    lenticel = (fnoise((0.7, 7.5)) > 1.35).astype(np.float64) * 0.72
    knot = (fnoise((2.2, 3.8)) > 1.95).astype(np.float64) * 0.85
    dark_mark = np.clip(lenticel + knot, 0.0, 0.88)[..., None]
    save_tex("birch_bark", birch_base * (1.0 - dark_mark) + np.array([38.0, 40.0, 44.0]) * dark_mark)

    save_tex("snag_bark", between("56585c", "8f9296", 0.48 + 0.18 * fnoise((11, 1.2)) + 0.08 * fnoise(1.0)))
    save_tex("spruce_needles", between("172b33", "3b5353", 0.58 + 0.20 * fnoise((3.0, 0.6)) + 0.08 * fnoise(1.2)))
    save_tex("pine_needles", between("192e2e", "3e554a", 0.56 + 0.19 * fnoise((2.5, 0.8)) + 0.08 * fnoise(1.1)))
    save_tex("juniper_needles", between("1d3538", "46605a", 0.56 + 0.18 * fnoise((1.8, 1.2)) + 0.09 * fnoise(0.8)))
    save_tex("willow_twigs", between("47382d", "7d634d", 0.52 + 0.18 * fnoise((5.0, 1.0)) + 0.10 * fnoise(0.9)))
    save_tex("heather_foliage", between("363a2e", "6a5c46", 0.52 + 0.20 * fnoise((1.8, 1.8)) + 0.10 * fnoise(0.7)))
    save_tex("snow", between("c0cedc", "e2e9ed", 0.55 + 0.14 * fnoise((3.0, 8.0)) + 0.07 * fnoise(1.0)))


if __name__ == "__main__":
    generate()
