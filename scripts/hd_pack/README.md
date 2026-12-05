# Color-Locked HD Texture & PBR Sidecar Pipeline

[`build_hd_pbr_pack.py`](build_hd_pbr_pack.py) upgrades stock W:ET textures into crisp, close-range HD diffuse + paired PBR sidecar packs (`_n`, `_orm`, `_h`) while **mathematically locking the original 2003 color scheme**.

## How Color Preservation Works

1. **OKLab Frequency Separation:** Converts both the Lanczos-upscaled stock reference and the AI-upscaled candidate into perceptually uniform OKLab `(L, a, b)`.
   - Chroma (`a`, `b`) defaults to `--chroma-lock 0.96` (set `1.0` for 100% stock hue/saturation).
   - Low-frequency lightness (`L`) comes strictly from the stock texture so every local region keeps its exact 2003 brightness and contrast.
   - Only **zero-mean high-frequency micro-detail** (`L_hd - blur(L_hd)`) is transferred from the upscaler.
2. **Exact-Zero / Exact-Opaque Alpha Pinning:** Pins upscaled alpha to `0` wherever the stock alpha is `0` and `255` wherever stock is `255`, preventing additive sprite veils and border streaks.
3. **Automated Drift Gate:** Downscales each result back to stock resolution and checks RGB MAE + OKLab ΔE, automatically clamping outliers back to `--chroma-lock 1.0`.

## Recommended Workflow (Pilot First)

1. Extract stock textures from your local `pak0.pk3` into a temporary directory outside the repo (never commit copyrighted assets).
2. Run a small pilot (e.g. `textures/oasis` or `textures/radar`) using a detail-generating tiled diffusion upscaler (such as **SUPIR** or **SDXL/Flux ControlNet Tile** at denoise `0.22–0.32` with circular/seamless tiling) via `--upscale-cmd`, or post-process an existing upscaled folder via `--upscaled-dir`:

```bash
python3 scripts/hd_pack/build_hd_pbr_pack.py \
    --stock-dir /tmp/et_stock/textures/oasis \
    --upscaled-dir /tmp/et_raw_hd/textures/oasis \
    --out-hd-dir /tmp/et_out/hd/textures/oasis \
    --out-pbr-dir /tmp/et_out/pbr/textures/oasis \
    --chroma-lock 0.98 \
    --detail-gain 1.20 \
    --ab-sheet /tmp/et_out/oasis_ab.png \
    --report /tmp/et_out/oasis_report.json
```

3. Review `/tmp/et_out/oasis_ab.png` (6-panel rows: Stock | Raw HD | Color-Locked HD | 3× Close-Up | `_n` | `_orm`) and test live in-game by dropping the PBR sidecars into `<fs_homepath>/etgold_pbr/` (strictly cosmetic and `sv_pure 1`-safe).
4. Optional: add `--dds-encoder texconv` (or `cuttlefish`) to compress diffuse/ORM to `BC7`, normals to `BC5`, and height maps to `BC4` (~4× lower VRAM so 1K/2K textures stay resident in ETGold's streaming budget), then validate and package the PBR sidecars with `etgold-modkit`.
