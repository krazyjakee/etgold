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
| `#188` | `r_expIbl`, `r_expIblIntensity` | `0`, `0.75` | Yes | Farbox cubemap when present; fog/lightgrid hemisphere probe otherwise. Water's Fresnel reflection takes the probe's hue and relative brightness at the classic reflection level (raw probe radiance flattened it to grey). Probe built lazily only while Visual Lab is on; attenuated per pixel by local baked light (dark interiors don't glow); `r_expIblIntensity` scales it |
| `#189` | `r_expDirLightgrid` | `0` | Yes | Falls back to flat lightgrid tint on empty/corrupt lightgrids |
| `#190` | `r_expVolumetricFog`, `r_expVolumetricIntensity` | `0`, `0.60` | Yes | Auto-bypasses without `q3map_sun` or CSM shadows. A thin, purely scattering, forward-scattering haze in a camera-attached cube (radius inside the shadow cascades) so shafts appear toward the sun without darkening the frame or sky; backs off with the map's own fog extinction (10% floor), so dense-fog maps aren't double-fogged |
| `#191` | `r_expLightFlicker`, `r_expDynamicShadows` | `0`, `0` | Yes | Only flickers fire/torch lights; hard cap `<= 2` shadow-casting point lights, picked by PVS + distance, independent of sun shadows; muzzle flashes never cast shadows |
| `#192` | `r_expMicroDetail`, `r_expMicroDetailStrength` | `0`, `0.45` | Yes | World-space triplanar close-up grain & relief on natural organic surfaces (bark/trunks, rocks, snow, dirt), matte-gated & distance/derivative-faded; skips crafted metal/doors/trim/panels, decals, signs, water & glass |
| `#193` | `r_expMultiScaleNormals`, `r_expPom` | `0`, `0` | Reload / Yes | Multi-scale normals: generated at map load, capped at `1024px`. POM applies live: height maps generated lazily (4 per frame) only while POM is on; opaque static walls only, grazing/distance fade |
| `#194` | `r_expWeatherSurfaces` | `0` | Yes | Inert unless active `Rain`/`Snow` weather & valid `SkyCeilingMap` |
| `#195` | `r_expFoliage` | `1` (graduated into ET Gold) | Yes | Strictly excludes opaque solid brushwork (even if named `grass`/`tree`); sway runs in the vertex stage (`q3_foliage_sway.wgsl`) of batches carrying a per-vertex sway weight: no CPU vertex rewrite or mesh re-upload |
| `#196` | `r_expWaterDepth`, `r_expUnderwaterFx` | `0`, `0` | Yes | Derives absorption tint from map `waterfogvars`; falls back without depth prepass; `r_waterQuality 0` disables depth water & caustics. Underwater lens ripple is a refraction post-process (`underwater_ripple.wgsl`), off at `r_waterQuality 0` / Classic / toggle off; underwater detection doesn't need `waterfogvars` |
| `#197` | `r_expSsr` | `0` | Yes | Strict roughness cutoff keeps matte custom textures matte |
| `#198` | `r_expAaMode`, `r_expSharpen` | `inherit`, `0.00` | Yes | Map-agnostic screen-space SMAA / TAA + CAS |
| `#199` | `r_expPatchSubdivisions` | `0` | Reload | Visual-only (`ClipMap` untouched); adaptive cap at `250k` projected patch vertices |
| `#200` | `r_expSoftParticles`, `r_expCombatDebris` | `0`, `0` | Yes | Soft particles: depth-blended on every VFX quality (depth copy pass + fade); Covert Ops smoke keeps `>= 60%` opacity. Debris: hard pool cap (`<= 64`) |
| `#201` | `r_expSkyAtmosphere` | `0` | Yes | Skips `CS_SKYBOXORG` portals & `r_fastsky`; hides halo if no `q3map_sun` |
| `#202` | `r_expPbrSidecars` | `0` | Reload | Cosmetic `_n`/`_r`/`_m`/`_h` only; never modifies `sv_pure 1` checksums |
| `#307` | `r_expParticleLighting` | `0` | Yes | Samples BSP lightgrid (neutral fallback if missing/empty) + sun wrap + nearby `CombatLightPool` lights; preserves `CovertSmoke` `>= 60%` opacity and clamped gain |
| `#308` | `r_expWaterTessellation`, `r_expWaterWaves` | `0`, `0` | Reload / Yes | Visual-only horizontal water subdivision (`<= 65,536` added verts; `ClipMap` untouched, waterfalls skipped) + boundary-pinned/small-pool-damped Gerstner waves & analytical normals; bypasses on `r_waterQuality 0` |
| `#309` | `r_expAlphaShadows` | `0` | Yes | Selective PVS + distance-gated (`<= 1800u`) `AlphaMode::Mask` sun shadow casting (fences, grates, swaying foliage); auto-bypasses without `q3map_sun` or `r_shadowQuality 0` |
| `#310` | `r_expVolumetricLocalLights` | `0` | Yes | Attaches `VolumetricLight` to PVS-budgeted (`<= 2`) fire/torch/lamp & non-muzzle combat lights inside the camera fog volume; works on indoor/no-sun maps with dense-fog density back-off |
| `#311` | `r_expMipBias` | `0.00` | Yes | Camera sampler LOD bias (`-1.5..=0.5`), composes cleanly with TAA's `-1.0` bias and removes `MipBias` cleanly on `0.0` / Classic |
| `#312` | `r_expMotionBlur` | `0.00` | Yes | Conservative shutter-angle `MotionBlur` (`scale * 0.5`) coordinating `MotionVectorPrepass` / `DepthPrepass` with TAA, SSR, SSAO & soft particles; HUD/viewmodel remain sharp |
| `#313` | `r_expShadowFilter`, `r_expContactShadows` | `inherit`, `0` | Yes | Camera `ShadowFilteringMethod` (`Hardware2x2`/`Gaussian`/`Temporal`) + 8-step depth-prepass sun contact shadow raymarch (`< 24u` viewmodel exclusion, `600u` fade); auto-bypasses without sun / shadows |
| `#314` | `r_expTintedGlassShadows` | `0` | Yes | Projects restrained colored sunlight cookie quads (`<= 32`, PVS-culled) from sunlit translucent stained-glass (`chroma >= 0.14`) via `ClipMap` rays; skips clear glass & no-sun maps |
| `#315` | `r_expMoodPreset` | `map` | Yes | Harmonized `ColorGrading` (`golden_hour`/`overcast`/`moonlit`/`war_film`) + sky horizon + fog + sun tint composed with `r_gamma`/`r_intensity`; never alters `q3map_sun` direction |
| `#316` | `r_expRayTracing` | `0` | Yes | GPU ray-query capability probe + feasibility ADR ([adr-ray-tracing-solari.md](adr-ray-tracing-solari.md)); safely auto-bypasses until upstream Bevy Solari supports `ExtendedMaterial` & lightmaps |

## Promotion Rubric (Visual Lab -> Standard Presets)

Before graduating any feature out of Visual Lab into `Enhanced` or `Ultra`:
1. **Stock + Custom Map Pass:** Verified across sunny outdoor (`oasis`), rainy/foggy (`radar`, `battery`), snowy/metallic (`fueldump`, `railgun`), indoor-only (`bremen`/`adlernest`), sky-portal, and synthetic edge-case BSP fixtures (`visual_lab_custom_maps.rs`).
2. **Performance Budget:** Maintains `>= 144 FPS` (Enhanced) / P99 `< 7 ms` on target mid-range GPU.
3. **Competitive Clarity:** Preserves enemy silhouettes, smoke screen occlusion parity, and `Classic` preset bit-for-bit isolation.

## Live Diagnostics (`Options -> SYSTEM -> Visual Lab`)

- **Map traits:** sky type (farbox / cloud-only / 3D portal / none), `q3map_sun`, fog, lightgrid, weather, IBL probe source, patch count + tessellation level, sidecar hits.
- **Frame-time delta:** the panel measures the Visual Lab cost on the current map. The *Off* side is sampled while Visual Lab is effectively off (master switch `0`, Classic preset or per-map opt-out), the *On* side while it is active; the readout shows `Off X ms -> On Y ms = +D ms (+P%)`. Both sides reset on map / preset changes, the side being measured restarts whenever a feature changes, and the first 30 frames after any change are skipped so pipeline compilation hitches don't skew it. Flip the master switch off and on for ~1 s each to get a number.
- **Per-feature notes:** every enabled feature reports `Active`, `Bypassed`, `Idle` or `Reload map`, with the reason / custom-map fallback (e.g. *Auto-bypassed: map has no q3map_sun*, *Fallback: empty lightgrid -> flat ambient tint*, *Idle: map has no Rain/Snow weather*, *Tessellated at map load: reload the map to apply*). Master switch off, Classic and `r_expDisabledMaps` mark every feature *Bypassed* with that reason.

## Regression Matrix & Sign-Off

- **Automated (`cargo test -p etgold-client --test visual_lab_custom_maps`):** clean-room synthetic IBSP + shader fixtures generated in-test (sunny farbox + sun + lightgrid + foliage + water + patches; no-sky indoor; dense `fogparms` + cloud-only sky; non-standard / degenerate shaders with a zero sun, zero-distance `fogvars`, broken deforms / tcMods, missing textures, a zero-area patch, 400+ patches, vertex-lit surfaces and no lightgrid; `props_skyportal`) are loaded through the real background map loader with **every** `r_exp*` flag on. The test asserts no panics, no NaN / inf in material params, sky uniforms, lights, fog, camera components and mesh attributes, and that the bypass rules fire (no sky -> hemisphere IBL fallback, no sun shafts, no sky atmosphere; portal -> no sky atmosphere; Classic / per-map opt-out -> every hook removed and every material flag cleared). It also checks that the archived cvars persist to `etconfig.cfg` and re-apply after a restart (isolated temp `fs_homepath`). With a local W:ET install (`$ETGOLD_ET_DIR` or `~/etlegacy`) the same pass runs on stock maps (`ETGOLD_VLAB_STOCK_MAPS`, default `oasis,radar`); it skips cleanly otherwise.
- **Screenshots (`scripts/visual_ab/capture_visual_lab.sh [OUT_DIR]`, GPU + display required):** per-feature on/off pairs (Enhanced preset, isolated temp `fs_homepath`, deterministic `--cam-pos` / `--cam-look`) on oasis / goldrush / radar (rain) plus battery shoreline water / underwater and radar foliage views, a shared Visual-Lab-off baseline per view, procedural CC0 `*_n.png` sidecars for `r_expPbrSidecars`, per-feature contact sheets (`report/<feature>/contact_sheet.png`, rows: on | off | 4x diff heatmap), `summary.tsv` (max MAE per feature, *visible change* flag) and the Options -> Visual Lab screen at 1280x720 / 1920x1080 (`--screenshot-screen options --options-tab visual_lab`). Use `ETGOLD_AB_CARGO_PROFILE=--profile=dev` for a quicker build and `ETGOLD_VL_FEATURES="ibl ssr"` to limit the run.
- Features whose effect needs motion or gameplay (flame flicker, soft particles, combat debris) or player / weapon models (directional lightgrid) show little or no difference in still map views; sign those off in-game.
