# ETGold Visual Lab — Opt-In Experimental Enhancements (M7)

The **Visual Lab** (`Options -> SYSTEM -> Visual Lab`) provides strictly **opt-in** (default `0` / Off), 100% copyright-safe rendering enhancements that can be toggled and A/B-tested live across both stock Wolfenstein: Enemy Territory maps and community custom maps.

## Guardrails & Defaults

- **Off by Default:** All `r_exp*` cvars default to `0` (`r_expAaMode "inherit"`, `r_expSharpen "0.00"`).
- **Master Kill-Switch:** Toggle `r_expEnabled 0/1` or click **Reset All to Off** at any time for instant before/after comparison.
- **Classic / Competitive Parity:** Selecting `VisualPreset::Classic` automatically bypasses every experimental hook.
- **Per-Map Opt-Out:** Use `r_expDisabledMaps` (or the **Disable for '<map>'** button in Visual Lab) to automatically pause experimental effects on any specific custom map.
- **Copyright & `sv_pure 1` Safety:**
  - All built-in effects are pure runtime shaders, procedural synthesis, or Bevy 0.20 post-processing—zero copyrighted assets are modified or redistributed.
  - Optional community PBR sidecar packs (`<homepath>/etgold_pbr/`, `r_expPbrSidecars 1`) load **cosmetic channels only** (`*_n`, `*_r`, `*_m`, `*_h`) outside the `sv_pure 1` `.pk3` manifest. Community packs must be **100% original / CC0 clean-room** works—never redistributed AI-upscaled or edited copies of id Software textures.

## Experimental Cvar Reference

| Issue | Cvar(s) | Default | Live? | Custom-Map Fallback |
| :--- | :--- | :--- | :--- | :--- |
| `#187` | `r_expEnabled`, `r_expDisabledMaps` | `0`, `""` | Yes | Master switch + per-map opt-out + live map diagnostics |
| `#188` | `r_expIbl`, `r_expIblIntensity` | `0`, `0.75` | Yes | Farbox cubemap when present; fog/lightgrid hemisphere probe otherwise |
| `#189` | `r_expDirLightgrid` | `0` | Yes | Falls back to flat lightgrid tint on empty/corrupt lightgrids |
| `#190` | `r_expVolumetricFog`, `r_expVolumetricIntensity` | `0`, `0.60` | Yes | Auto-bypasses without `q3map_sun` or CSM shadows; clamps on dense fog |
| `#191` | `r_expLightFlicker`, `r_expDynamicShadows` | `0`, `0` | Yes | Only flickers fire/torch lights; hard cap `<= 2` shadow-casting point lights |
| `#192` | `r_expMicroDetail`, `r_expMicroDetailStrength` | `0`, `0.45` | Yes | Distance-faded; skips decals, fullbright signs, water, glass & `>= 1024px` HD textures |
| `#193` | `r_expMultiScaleNormals`, `r_expPom` | `0`, `0` | Reload / Live | Caps generation at `512px`; POM restricted to opaque static walls with grazing/distance fade |
| `#194` | `r_expWeatherSurfaces` | `0` | Yes | Inert unless active `Rain`/`Snow` weather & valid `SkyCeilingMap` |
| `#195` | `r_expFoliage` | `0` | Yes | Strictly excludes opaque solid brushwork (even if named `grass`/`tree`) |
| `#196` | `r_expWaterDepth`, `r_expUnderwaterFx` | `0`, `0` | Yes | Derives absorption tint from map `waterfogvars`; falls back without depth prepass |
| `#197` | `r_expSsr` | `0` | Yes | Strict roughness cutoff keeps matte custom textures matte |
| `#198` | `r_expAaMode`, `r_expSharpen` | `inherit`, `0.00` | Yes | Map-agnostic screen-space SMAA / TAA + CAS |
| `#199` | `r_expPatchSubdivisions` | `0` | Reload | Visual-only (`ClipMap` untouched); adaptive cap at `250k` projected patch vertices |
| `#200` | `r_expSoftParticles`, `r_expCombatDebris` | `0`, `0` | Yes | Preserves Covert Ops smoke occlusion invariants; hard pool cap (`<= 64` debris) |
| `#201` | `r_expSkyAtmosphere` | `0` | Yes | Skips `CS_SKYBOXORG` portals & `r_fastsky`; hides halo if no `q3map_sun` |
| `#202` | `r_expPbrSidecars` | `0` | Reload | Cosmetic `_n`/`_r`/`_m`/`_h` only; never modifies `sv_pure 1` checksums |

## Promotion Rubric (Visual Lab -> Standard Presets)

Before graduating any feature out of Visual Lab into `Enhanced` or `Ultra`:
1. **Stock + Custom Map Pass:** Verified across sunny outdoor (`oasis`), rainy/foggy (`radar`, `battery`), snowy/metallic (`fueldump`, `railgun`), indoor-only (`bremen`/`adlernest`), sky-portal, and synthetic edge-case BSP fixtures (`visual_lab_custom_maps.rs`).
2. **Performance Budget:** Maintains `>= 144 FPS` (Enhanced) / P99 `< 7 ms` on target mid-range GPU.
3. **Competitive Clarity:** Preserves enemy silhouettes, smoke screen occlusion parity, and `Classic` preset bit-for-bit isolation.
