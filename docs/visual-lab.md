# ETGold Visual Lab — Graduated Enhancements & Opt-In Experimental Effects

The **Visual Lab** (`Options -> SYSTEM -> Visual Lab`) exposes 100% copyright-safe rendering cvars (`r_exp*`) spanning two layers: calibrated enhancements **graduated into the default `ET Gold` preset**, and strictly **opt-in experimental / deprecated** effects gated behind `r_expEnabled 1`.

## Guardrails & Defaults

- **Two-Tier Activation:**
  - **Graduated `ET Gold` Defaults:** Calibrated core features (`r_expIbl`, `r_expDirLightgrid`, `r_expMicroDetail`, `r_expWeatherSurfaces`, `r_expFoliage`, `r_expSkyAtmosphere`, `r_expPbrSidecars`, `r_expAlphaShadows`, `r_expShadowFilter`, `r_expLightmapAo`, `r_expHybridSun`, `r_expAerialPerspective`, `r_expNightLighting`, `r_expWaterSplashes`, `r_expAmbientParticles`, `r_expThermalShimmer`) default **On** under `VisualPreset::EtGold` and run even while `r_expEnabled 0`. Each can still be overridden individually via console cvars or Custom graphics settings.
  - **Experimental & Deprecated Opt-Ins:** Every non-graduated `r_exp*` feature defaults **Off** (or neutral: `inherit`, `map`, `0.00`, `1.00`) and only takes effect when `r_expEnabled 1`.
- **Master Experimental Switch:** Toggle `r_expEnabled 0/1` to enable or bypass all experimental and deprecated hooks at once without affecting graduated `ET Gold` defaults.
- **Classic / Competitive Parity:** Selecting `VisualPreset::Classic` automatically bypasses **every** `r_exp*` hook—both graduated `ET Gold` features and experimental/deprecated opt-ins.
- **Per-Map Opt-Out:** Use `r_expDisabledMaps` (or the **Disable for '<map>'** button in Visual Lab) to bypass all graduated and experimental `r_exp*` effects on specific custom maps.
- **Copyright & `sv_pure 1` Safety:**
  - All built-in effects are pure runtime shaders, procedural synthesis, or Bevy 0.20 post-processing—zero copyrighted assets are modified or redistributed.
  - Optional community PBR sidecar packs (`<homepath>/etgold_pbr/`, `r_expPbrSidecars 1`) load **cosmetic channels only** (`*_n`, `*_r`, `*_m`, `*_h`) outside the `sv_pure 1` `.pk3` manifest. Community packs must be **100% original / CC0 clean-room** works—never redistributed AI-upscaled or edited copies of id Software textures.

## Master Switch & Per-Map Opt-Out

| Cvar | Default | Live? | Behavior |
| :--- | :--- | :--- | :--- |
| `r_expEnabled` | `0` | Yes | Master gate for experimental and deprecated `r_exp*` features (graduated `ET Gold` features still run under `ET Gold` when `0`) |
| `r_expDisabledMaps` | `""` | Yes | Comma/semicolon/whitespace-separated map stems on which all graduated and experimental `r_exp*` hooks are bypassed |

## Graduated `ET Gold` Defaults (Active Under `ET Gold` Even When `r_expEnabled 0`)

| Cvar(s) | Default (`ET Gold`) | Live? | Notes & Custom-Map Fallback |
| :--- | :--- | :--- | :--- |
| `r_expIbl`, `r_expIblIntensity` | `1`, `0.75` | Yes | Farbox cubemap when present; fog/lightgrid hemisphere probe otherwise. Water's Fresnel reflection takes the probe's hue and relative brightness at the classic reflection level. Attenuated per pixel by local baked light so dark interiors don't glow; `r_expIblIntensity` scales `0.0..=2.0` |
| `r_expDirLightgrid` | `1` | Yes | Directional BSP lightgrid shading for characters/weapons/props; falls back to flat lightgrid tint on empty/corrupt lightgrids |
| `r_expMicroDetail`, `r_expMicroDetailStrength` | `1`, `0.45` | Yes | World-space triplanar close-up grain & relief on natural organic surfaces (bark/trunks, rocks, snow, dirt), matte-gated & distance/derivative-faded; skips crafted metal/doors/trim/panels, decals, signs, water & glass (`0.0..=1.0`) |
| `r_expWeatherSurfaces` | `1` | Yes | `SkyCeilingMap`-driven rain wetness/ripples & snow frost glint; inert unless active `Rain`/`Snow` weather & valid `SkyCeilingMap` |
| `r_expFoliage` | `1` | Yes | Vertex-stage foliage wind sway (`q3_foliage_sway.wgsl`) & sun backlight translucency; strictly excludes opaque solid brushwork (even if named `grass`/`tree`) |
| `r_expSkyAtmosphere` | `1` | Yes | Sky-to-fog horizon blending & cloud-veiled `q3map_sun` Mie halo; skips `CS_SKYBOXORG` portals & `r_fastsky`; hides halo if no `q3map_sun` |
| `r_expPbrSidecars` | `1` | Reload | Local cosmetic PBR sidecars (`*_n`, `*_r`, `*_m`, `*_h`) from `<homepath>/etgold_pbr/`; never modifies `sv_pure 1` checksums |
| `r_expAlphaShadows` | `1` | Yes | Selective PVS + distance-gated (`<= 1800u`) `AlphaMode::Mask` sun shadow casting (fences, grates, swaying foliage); auto-bypasses without `q3map_sun` or `r_shadowQuality 0` |
| `r_expShadowFilter` | `gaussian` | Yes | Camera `ShadowFilteringMethod` (`inherit` / `hardware2x2` / `gaussian` / `temporal`; defaults to `inherit` in `Classic`) |
| `r_expLightmapAo` | `0.85` | Yes | Lightmapped SSAO + ORM cavity AO modulation strength (`0.0..=1.0`) |
| `r_expHybridSun` | `0.72` | Yes | Hybrid real-time CSM sun + baked indirect GI split (`0.0..=1.0`) |
| `r_expAerialPerspective` | `0.28` | Yes | Physical distance/height aerial perspective haze (`0.0..=1.0`) |
| `r_expNightLighting` | `1.00` | Yes | Night lighting realism (`0.0..=1.0`): night-only HDR lamp/window glow + bloom, scotopic (Purkinje) night vision, shadow-lift grading, nearest-lamp specular budget, in-air lamp scattering, and narrow eye adaptation |
| `r_expWaterSplashes` | `1` | Yes | Realistic shader-driven water splashes (`water_splash.wgsl`): dispersive specular ripples, organic lacy whitewater foam, 3D flaring liquid splash crowns, shoreline clamping, water-body tinting, and procedural droplet/sheet sprites clipped at the waterline |
| `r_expAmbientParticles` | `1` | Yes | Camera-local biome-aware `bevy_hanabi` ambient micro-atmosphere: wind-driven snow spindrift, desert sand wisps, sunlit dust motes, low mist wisps (`SkyCeilingMap`-clamped outdoors), and rising fire embers; respects `cg_atmosphericEffects` and pauses underwater |
| `r_expThermalShimmer` | `1` | Yes | Depth-aware screen-space heat haze (`thermal_shimmer.wgsl`) above visible flames, flamethrowers, burning wrecks, and explosions plus subtle distant mirage on sunlit desert maps; excludes viewmodels/foreground geometry and detaches for zero cost when idle |

## Experimental Opt-In Cvars (Gated Behind `r_expEnabled 1`)

| Cvar(s) | Default | Live? | Notes & Custom-Map Fallback |
| :--- | :--- | :--- | :--- |
| `r_expVolumetricFog`, `r_expVolumetricIntensity` | `0`, `0.60` | Yes | Auto-bypasses without `q3map_sun` or CSM shadows. Forward-scattering haze in a camera-attached cube so sun shafts appear without darkening the frame or sky; backs off with map fog extinction (10% floor; `0.0..=2.0`) |
| `r_expLightFlicker`, `r_expDynamicShadows` | `0`, `0` | Yes | Flickers fire/torch lights; hard cap `<= 2` shadow-casting point lights picked by PVS + distance, independent of sun shadows; muzzle flashes never cast shadows |
| `r_expWaterDepth`, `r_expUnderwaterFx` | `0`, `0` | Yes | Depth-aware water absorption/shoreline foam (derives absorption tint from map `waterfogvars`) & underwater caustics/lens ripple (`underwater_ripple.wgsl`); bypassed at `r_waterQuality 0` |
| `r_expSsr` | `0` | Yes | Screen-Space Reflections on smooth water/ice/metal/wet surfaces; strict roughness cutoff keeps matte custom textures matte |
| `r_expSoftParticles`, `r_expCombatDebris` | `0`, `0` | Yes | Soft particles: depth-blended smoke/fire/explosion particles (Covert Ops smoke keeps `>= 60%` opacity). Debris: procedural 3D brass casings & impact debris (hard pool cap `<= 64`) |
| `r_expParticleLighting` | `0` | Yes | Samples BSP lightgrid (neutral fallback if empty) + sun wrap + nearby `CombatLightPool` lights; preserves `CovertSmoke` `>= 60%` opacity and clamped gain |
| `r_expWaterTessellation`, `r_expWaterWaves` | `0`, `0` | Reload / Yes | Visual-only horizontal water subdivision (`0..=2`, `<= 65,536` added verts, `ClipMap` untouched, waterfalls skipped) + boundary-pinned/small-pool-damped Gerstner waves & analytical normals; bypasses on `r_waterQuality 0` |
| `r_expVolumetricLocalLights` | `0` | Yes | Attaches `VolumetricLight` to PVS-budgeted (`<= 2`) fire/torch/lamp & non-muzzle combat lights inside the camera fog volume; works on indoor/no-sun maps with dense-fog back-off |
| `r_expMotionBlur` | `0.00` | Yes | Conservative shutter-angle `MotionBlur` (`0.0..=1.0`, `scale * 0.5`) coordinating `MotionVectorPrepass` / `DepthPrepass`; HUD and viewmodel remain sharp |
| `r_expTintedGlassShadows` | `0` | Yes | Projects restrained colored sunlight cookie quads (`<= 32`, PVS-culled) from sunlit translucent stained glass (`chroma >= 0.14`) via `ClipMap` rays; skips clear glass & no-sun maps |
| `r_expMoodPreset` | `map` | Yes | Harmonized `ColorGrading` (`map` / `golden_hour` / `overcast` / `moonlit` / `war_film`) + sky horizon + fog + sun tint composed with `r_gamma`/`r_intensity`; never alters `q3map_sun` direction |
| `r_expRayTracing` | `0` | Yes | GPU ray-query capability probe + feasibility ADR ([adr-ray-tracing-solari.md](adr-ray-tracing-solari.md)); safely auto-bypasses until upstream Bevy Solari supports `ExtendedMaterial` & lightmaps |
| `r_expVrr` | `0` | Yes | VRR (G-Sync / FreeSync) smart frame pacing & low-latency frame cap |
| `r_expMotionVectors` | `0` | Yes | True per-object motion vectors & velocity-aware TAA / motion blur |
| `r_expSmoothAnimations` | `0` | Yes | Frame-rate-independent smooth VFX, viewmodel & character sub-frame animations |
| `r_expCrt`, `r_expCrtCurvature`, `r_expCrtScanlines` | `0`, `0.25`, `0.35` | Yes | CRT monitor post-process shader with configurable glass barrel curvature (`0.0..=1.0`) and scanline darkness/beam narrowing (`0.0..=1.0`) |
| `r_expTonemap` | `inherit` | Yes | Experimental tonemapping operator override (`inherit` / `tonymcmapface` / `agx` / `aces` / `blender`) |
| `r_expContrast`, `r_expSaturation` | `1.00`, `1.00` | Yes | Post-grade contrast (`0.8..=1.5`) and saturation (`0.5..=1.6`) multipliers |
| `r_expLampShadows` | `0` | Yes | Player/model shadows cast by the nearest street lamps on night maps |

## Deprecated Opt-In Cvars (Gated Behind `r_expEnabled 1`)

Higher-cost or superseded toggles kept available behind `r_expEnabled 1` for experimentation and A/B testing:

| Cvar(s) | Default | Live? | Notes & Custom-Map Fallback |
| :--- | :--- | :--- | :--- |
| `r_expMultiScaleNormals`, `r_expPom` | `0`, `0` | Reload / Yes | Multi-scale normals: generated at map load, capped at `1024px` (procedural 512px normals stay active by default). POM applies live with lazy height maps (4/frame) on opaque static walls only with grazing/distance fade |
| `r_expAaMode`, `r_expSharpen` | `inherit`, `0.00` | Yes | Screen-space SMAA / TAA override (`inherit` / `smaa` / `taa`) + Contrast Adaptive Sharpening (`0.0..=1.0`); standard `r_antialiasing` leads in `ET Gold` |
| `r_expPatchSubdivisions` | `0` | Reload | Adaptive Bezier patch tessellation tier (`0` = stock `sub=6`, `1` = 1.5x, `2` = 2x); visual-only (`ClipMap` untouched), capped at `250k` projected patch vertices |
| `r_expMipBias` | `0.00` | Yes | Manual camera texture sampler LOD bias (`-1.5..=0.5`), composes with TAA's `-1.0` bias and removes `MipBias` cleanly on `0.0` / `Classic` |
| `r_expContactShadows` | `0` | Yes | 8-step depth-prepass sun contact shadow raymarch (`< 24u` viewmodel exclusion, `600u` fade); auto-bypasses without sun / shadows |
| `r_expMaterialRealism` | `0` | Yes | Upgraded snow crust/glints, concrete macro weathering & foliage rim |
| `r_expInteriorLights` | `0` | Yes | Warm real-time interior point-light diffuse spill |
| `r_expDeluxemaps` | `0` | Reload | Load-time BSP directional deluxemaps (map reload required) |

## Promotion Rubric (Visual Lab -> `ET Gold` Default)

Before graduating any feature out of `r_expEnabled` into the default `ET Gold` preset:
1. **Stock + Custom Map Pass:** Verified across sunny outdoor (`oasis`), rainy/foggy (`radar`, `battery`), snowy/metallic (`fueldump`, `railgun`), indoor-only (`bremen`/`adlernest`), sky-portal, and synthetic edge-case BSP fixtures (`visual_lab_custom_maps.rs`).
2. **Performance Budget:** Maintains `>= 144 FPS` (`ET Gold`) / P99 `< 7 ms` on target mid-range GPU.
3. **Competitive Clarity:** Preserves enemy silhouettes, smoke screen occlusion parity, and `Classic` preset bit-for-bit isolation.

## Live Diagnostics (`Options -> SYSTEM -> Visual Lab`)

- **Map traits:** sky type (farbox / cloud-only / 3D portal / none), `q3map_sun`, fog, lightgrid, weather, IBL probe source, patch count + tessellation level, sidecar hits.
- **Frame-time delta:** the panel measures the Visual Lab cost on the current map. The *Off* side is sampled while Visual Lab is effectively off (master switch `0`, `Classic` preset, or per-map opt-out), the *On* side while it is active; the readout shows `Off X ms -> On Y ms = +D ms (+P%)`. Both sides reset on map / preset changes, the side being measured restarts whenever a feature changes, and the first 30 frames after any change are skipped so pipeline compilation hitches don't skew it.
- **Per-feature notes:** every enabled feature reports `Active`, `Bypassed`, `Idle`, or `Reload map`, with the reason / custom-map fallback (e.g. *Auto-bypassed: map has no q3map_sun*, *Fallback: empty lightgrid -> flat ambient tint*, *Idle: map has no Rain/Snow weather*, *Tessellated at map load: reload the map to apply*). `Classic` and `r_expDisabledMaps` mark every feature *Bypassed* with that reason; turning `r_expEnabled 0` marks experimental and deprecated features *Bypassed*.

## Regression Matrix & Sign-Off

- **Automated (`cargo test -p etgold-client --test integration visual_lab_custom_maps`):** clean-room synthetic IBSP + shader fixtures generated in-test (sunny farbox + sun + lightgrid + foliage + water + patches; no-sky indoor; dense `fogparms` + cloud-only sky; non-standard / degenerate shaders with a zero sun, zero-distance `fogvars`, broken deforms / tcMods, missing textures, a zero-area patch, 400+ patches, vertex-lit surfaces and no lightgrid; `props_skyportal`) are loaded through the real background map loader with **every** `r_exp*` flag on. The test asserts no panics, no NaN / inf in material params, sky uniforms, lights, fog, camera components and mesh attributes, and that the bypass rules fire (no sky -> hemisphere IBL fallback, no sun shafts, no sky atmosphere; portal -> no sky atmosphere; `Classic` / per-map opt-out -> every hook removed and every material flag cleared). It also checks that the archived cvars persist to `etconfig.cfg` and re-apply after a restart (isolated temp `fs_homepath`). With a local W:ET install (`$ETGOLD_ET_DIR` or `~/etlegacy`) the same pass runs on stock maps (`ETGOLD_VLAB_STOCK_MAPS`, default `oasis,radar`); it skips cleanly otherwise.
- **Screenshots (`scripts/visual_ab/capture_visual_lab.sh [OUT_DIR] [extra scene.sh flags...]`, GPU + display required):** thin wrapper over `scripts/scene.sh` + `scenes/visual_ab/visual_lab.toml` (default `OUT_DIR` is `target/visual-lab`). Stages procedural CC0 PBR normal-map sidecars (`ab_diff pbr-sidecar-fixture`) into an isolated temp seed homepath (`ETGOLD_SCENE_SEED_HOME`), captures the `ET Gold` Visual Lab still-view feature matrix in a single launch, and writes:
  - `$OUT/report/contact_sheet.png` — off-vs-on + 4x diff heatmap contact sheet
  - `$OUT/report/report.tsv` — per-variant diff metrics table
  - `$OUT/contact_sheet.png` — raw capture grid sheet
  Supported environment variables: `ETGOLD_ET_DIR` (default `~/etlegacy`), `ETGOLD_AB_CARGO_PROFILE` (default `--release`; set e.g. `--profile=dev` for a debug build), `ETGOLD_AB_WIDTH` / `ETGOLD_AB_HEIGHT` (default `1280`×`720`), `ETGOLD_VL_TIMEOUT` (default `600`), and `ETGOLD_KEEP_HOMEPATH=1`. Any trailing CLI flags are forwarded to `scripts/scene.sh` (e.g. `--headless`, `--bin <path>`, `--compare <dir>`).
- Features whose effect needs motion or gameplay (flame flicker, soft particles, combat debris) or player / weapon models (directional lightgrid) show little or no difference in still map views; sign those off in-game.
