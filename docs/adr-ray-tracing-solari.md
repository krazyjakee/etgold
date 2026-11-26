# ADR: Hardware Ray-Traced GI & Shadows (Bevy Solari / BVH)

- **Status:** Deferred (**No-Go** for Bevy 0.20)
- **Date:** 2026-11-26
- **Issue:** `#316` — `[Visual Lab] Feasibility Spike: Hardware Ray-Traced GI & Shadows (Bevy Solari / BVH)`
- **Scope:** `etgold-client` (`render::visual_lab`, `render::material`, `render::bsp_loader`, `render::lighting`)
- **Evaluated Stack:** Bevy `0.20.1`, `wgpu 30.0.2` / `wgpu-hal 30.0.2` / `wgpu-types 30.0.2`

---

## 1. Context & Goal

Evaluate whether Bevy 0.20's experimental hardware ray-tracing infrastructure (`bevy_solari` + `wgpu` ray queries / BLAS–TLAS acceleration structures) can coexist with ETGold's hybrid `Q3EnhancedMaterial` + IBSP v47 baked lightmap renderer to deliver real-time ray-traced shadows and bounce GI strictly behind an opt-in Visual Lab gate (`r_expRayTracing 0/1`, default `0`).

Any solution must satisfy ETGold's Visual Lab guardrails:

1. **Zero regression on non-RT hardware:** Builds, startup, and rendering must never fail on GPUs/drivers lacking ray-tracing extensions (Intel iGPUs, GTX 10-series, Intel Macs, headless/CI software adapters).
2. **`sv_pure 1` & copyright safety:** Acceleration structures must be built purely from runtime-loaded BSP and model geometry without modifying assets.
3. **Competitive frame-time budget:** Stay within ETGold's `< 7 ms` P99 / `>= 144 FPS` Enhanced target on stock maps (`oasis`, `radar`, `fueldump`).

---

## 2. Hardware, Backend & Runtime Capability Requirements

### 2.1 `wgpu 30.0.2` & Bevy `0.20.1` Requirements

In `wgpu-types 30.0.2` (the exact `wgpu` version pinned by `bevy_render 0.20.1`), hardware ray tracing is exposed behind native-only experimental feature flags:

- `WgpuFeatures::EXPERIMENTAL_RAY_QUERY` (`FeaturesWGPU::EXPERIMENTAL_RAY_QUERY = 1 << 32`): enables WGSL `ray_query` / `acceleration_structure` bindings and BLAS/TLAS construction.
- `WgpuFeatures::EXPERIMENTAL_RAY_TRACING_PIPELINES` (`1 << 24`): enables dedicated ray-tracing shader pipelines (optional; `bevy_solari` uses compute-shader ray queries).
- Acceleration-structure device limits (`wgpu::Limits`, default `0` unless supported and requested):
  - `max_blas_primitive_count`
  - `max_blas_geometry_count`
  - `max_tlas_instance_count`
  - `max_acceleration_structures_per_shader_stage`
  - `max_buffers_and_acceleration_structures_per_shader_stage`

### 2.2 Per-Backend Hardware Requirements (`wgpu-hal 30.0.2`)

| Backend | Required Extensions / Hardware | Notes in `wgpu-hal 30.0.2` |
| :--- | :--- | :--- |
| **Vulkan** | `VK_KHR_ray_query`, `VK_KHR_acceleration_structure`, `VK_KHR_deferred_host_operations`, `VK_KHR_buffer_device_address` | Verified on local **NVIDIA GeForce RTX 3090** (driver `610.43.02`, Vulkan `1.3.275`): all four extensions present. Mesa 25 `llvmpipe` also exposes these extensions in CPU software emulation, so software adapters must be filtered out explicitly. |
| **DX12** | DXR Tier 1.1 (`D3D12_RAYTRACING_TIER_1_1`), Shader Model 6.5+ via DXC | Requires `dxcompiler.dll` or `statically-linked-dxc` (Bevy defaults to FXC when DXC is absent). |
| **Metal** | Metal 2.4+ (`supportsRaytracing`, Apple Silicon M1+ / AMD RDNA2+) | Unsupported on Intel Macs and older GPUs. |
| **OpenGL / WebGL / WebGPU** | **Unsupported** | `EXPERIMENTAL_RAY_QUERY` is native-only (`all_native_mask()`). |

### 2.3 Safe Runtime Capability Probing & Fallback

In `bevy_render 0.20.1` (`initialize_renderer`), `WgpuSettingsPriority::Functionality` already requests `adapter.features()` with `wgpu::ExperimentalFeatures::enabled()` when available without failing on adapters that lack them.

ETGold implements passive startup probing in `crates/etgold-client/src/render/visual_lab/ray_tracing.rs`:

- `RayTracingProbePlugin` reads `RenderDevice::features()` and `RenderAdapterInfo` once during `RenderStartup` and publishes a `RayTracingCapability` snapshot into the main world via a lock-free `Arc<OnceLock<_>>`.
- `evaluate_rt_capability` checks `WgpuFeatures::EXPERIMENTAL_RAY_QUERY` and rejects CPU software adapters (`llvmpipe`, `lavapipe`, `SwiftShader`, `Microsoft Basic Render Driver`).
- `WgpuSettings::features` is **never modified**, guaranteeing zero startup failures on non-RT GPUs, Intel iGPUs, macOS, or CI.
- `bevy_solari` (`bevy_internal 0.20.1` optional feature `bevy_solari = ["dep:bevy_solari", "bevy_pbr"]`) is **not** added to `etgold-client`'s dependencies.

---

## 3. Compatibility Audit Against ETGold's Rendering Architecture

### 3.1 `Q3EnhancedMaterial` vs. `bevy_solari`

ETGold's world and model surfaces use `Q3EnhancedMaterial` (`ExtendedMaterial<StandardMaterial, Q3EnhancedExtension>` + `q3_enhanced.wgsl`) rather than plain `StandardMaterial`:

- **Multi-stage Q3 shaders:** Up to `Q3_MAX_STAGE_LAYERS` composited texture stages with arbitrary `blendFunc` (`GL_SRC_ALPHA`, `GL_ONE`, `GL_DST_COLOR`, inverse filter `Q3_FLAG_BASE_INVERT_FILTER`), `tcMod` (`scale`/`scroll`/`rotate`/`turb`/`transform`), `tcGen environment`, GPU/CPU `rgbGen`/`alphaGen` waveforms, `animMap`, and localized brush fog (`Q3_FLAG_FOG_PASS`).
- **Solari incompatibility:** In Bevy `0.20.1`, `bevy_solari` (`SolariLighting` / `RaytracingMesh3d`) replaces the PBR lighting pass with a ReSTIR direct + GI ray-query pass backed by a fixed GPU material table built exclusively from `StandardMaterial` (`MeshMaterial3d<StandardMaterial>`). Custom `MaterialExtension` fragment shaders (`q3_enhanced.wgsl`) are not evaluated during ray hits or primary G-buffer shading.
- **Baked IBSP v47 lightmaps (`r_mapOverBrightBits`):** W:ET maps ship artist-baked 128×128 RGB8 lightmaps decoded with gamma-space `x4` overbright (`DEFAULT_LIGHTMAP_OVERBRIGHT = 4.0`, `Q3_FLAG_HAS_LIGHTMAP`), encoding `q3map_surfacelight` area emitters, sky bounce, and map-specific mood. Replacing baked lightmaps with Solari ReSTIR GI breaks maps that rely on `q3map_surfacelight` without point-light entities (dark interiors / wrong colour balance), while adding Solari GI on top of baked lightmaps causes severe double-lighting.

### 3.2 Alpha-Tested Foliage, Grates & `distanceCull`

W:ET levels rely extensively on alpha-cutout geometry: barbed wire, grates, chain-link fences, bushes, and grass (`AlphaMode::Mask`, `alphaFunc GE128`, inverted `alphaFunc LT128` via `Q3_FLAG_ALPHA_LT128`, and distance-faded foliage via `Q3_FLAG_DISTANCE_CULL`).

- Bevy 0.20's `bevy_solari` treats BLAS geometry as opaque triangles and does not evaluate custom shader alpha-mask predicates or `distanceCull` fade thresholds during traversal.
- Without per-hit alpha-mask evaluation against multi-stage Q3 textures, grates, fences, and foliage canopies cast solid opaque shadow blocks and falsely occlude bounce light.

### 3.3 Dynamic MD3 / MDM / MDC Skinned Characters & Deformed Surfaces

ETGold animates several mesh classes on the CPU:

- **Skeletal characters:** `.mdm`/`.mdx` players are CPU-skinned per frame into vertex buffers in `render/characters.rs` (`animate_characters_system`, with continuous LOD `collapse_map`).
- **Weapons & props:** `.md3` vertex-morphed models in `render/models.rs`.
- **World deforms & foliage sway:** `deformVertexes` (`wave`, `move`, `bulge`, `autosprite` in `render/bsp_loader.rs`) and Visual Lab wind sway (`render/visual_lab/foliage.rs`).

For hardware ray tracing to shadow or bounce off moving players and deformed brushwork, every updated vertex buffer requires a per-frame BLAS refit (or full rebuild when LOD index counts change) plus a TLAS rebuild. In a 32-player W:ET match (32 skinned bodies + heads + accessories + held weapons + viewmodels), per-frame CPU-to-GPU vertex uploads followed by BLAS refits introduce substantial synchronization overhead and frame-time jitter.

### 3.4 BSP PVS Culling & `SUN_SHADOW_CASTER_LAYER`

ETGold accelerates rendering using two domain-specific structures:

- Cluster-based BSP PVS culling (`pvs_visibility_system`) hides world batches and models outside the viewer's Potentially Visible Set.
- Merged depth-only world shadow batches on `SUN_SHADOW_CASTER_LAYER` (layer 27) render CSM sun shadows in minimal draw calls without running per-material shaders.

Hardware ray-traced shadows and multi-bounce GI cannot cull geometry to the camera frustum or tightly to PVS without light leaking (walls behind the camera must still block sunlight and contribute bounce). Maintaining an unculled world TLAS alongside PVS-culled raster batches duplicates geometry residency and prevents PVS culling from bounding RT memory and traversal cost.

---

## 4. Frame-Time Budget Analysis

Target Visual Lab budget: **`< 7.0 ms` P99 (`>= 144 FPS`)** on Enhanced preset across stock maps (`oasis`, `radar`, `fueldump`).

| Hardware Tier | Enhanced Raster Baseline (1080p–1440p) | Estimated Full Solari RT Pass (TLAS/BLAS + 1 spp ReSTIR GI/Direct + Denoiser) | Verdict vs. `< 7 ms` P99 |
| :--- | :--- | :--- | :--- |
| **High-End RT** (e.g. local **RTX 3090**, 82 RT cores, Vulkan 1.3) | `~1.8–3.0 ms` | `+2.5–4.5 ms` (at 1440p; tight when stacked with SSR/Volumetrics/TAA) | Marginal; leaves little headroom for 32-player combat + VFX |
| **Target Mid-Range RT** (RTX 3060 / RX 6600 XT / Arc A750) | `~3.2–4.8 ms` | `+5.5–9.5 ms` | **Exceeds `< 7 ms` P99 budget** |
| **Non-RT / iGPU / Software** (Intel UHD/Xe, GTX 10xx, Intel Mac, `llvmpipe`) | `~5.0–12.0 ms` | Unsupported (or `> 50 ms` under software Vulkan) | **Unsupported / Unplayable** |

Note: Solari's denoised GI quality in Bevy 0.20 also relies on optional NVIDIA DLSS Ray Reconstruction (`dlss` feature, proprietary SDK, NVIDIA RTX only), leaving non-NVIDIA GPUs with noticeable temporal lag or noise on fast FPS camera pans.

---

## 5. Decision (Go / No-Go)

**Decision: NO-GO (Defer) for Bevy 0.20 / `bevy_solari` integration.**

1. Keep `r_expRayTracing` (default `0`) registered in Visual Lab with passive startup capability probing (`RayTracingProbePlugin`) and explicit `FeatureStatus::Bypassed` diagnostics linking to this ADR.
2. Do **not** add `bevy_solari` or alter `WgpuSettings` device-creation requirements in `etgold-client`.
3. Deliver the visual wins players actually want on stock and custom W:ET maps through fast, `Q3EnhancedMaterial`-native, cross-GPU **raster Visual Lab features** that preserve baked lightmap artistry and `< 7 ms` P99 performance:
   - **`#309` Alpha-Cutout & Foliage Sun Shadows (`r_expAlphaShadows`):** Native `AlphaMode::Mask` shadow casting for grates, fences, and foliage canopies.
   - **`#313` Shadow Softness Filtering & Screen-Space Contact Shadows (`r_expShadowFilter`, `r_expContactShadows`):** Smooth CSM penumbras (`Gaussian`/`Temporal`) plus depth-prepass contact shadows for crisp grounding without BVH overhead.
   - **`#314` Tinted-Glass Sunlight Projections (`r_expTintedGlassShadows`):** Stained-glass coloured sunlight projections in raster.
   - **`#310` Local Point-Light Volumetric Scattering (`r_expVolumetricLocalLights`):** PVS-budgeted atmospheric scattering around torches, fires, and explosions.
   - **`#188` / `#189` Sky-Derived IBL & Directional BSP Lightgrid (`r_expIbl`, `r_expDirLightgrid`):** Map-matched indirect specular and directional ambient shading for dynamic characters and weapons.

---

## 6. Upstream Milestones & Revisit Criteria

Re-open a focused **RT-shadows-only** (not full GI replacement) prototype only when **all** of the following upstream milestones are met:

1. **Custom material & lightmap coexistence:** Upstream Bevy RT / `bevy_solari` supports custom `MaterialExtension` surfaces (or an opt-in shadow-ray-only pass) that composes non-destructively with baked `Lightmap`s rather than replacing them.
2. **Alpha-mask BLAS traversal:** Native support for `AlphaMode::Mask` / custom any-hit alpha-test evaluation in Bevy's RT pipeline so foliage and grates cast accurate cutout shadows.
3. **Stabilized `wgpu` ray queries:** `wgpu` graduates ray queries out of `EXPERIMENTAL_RAY_QUERY` ([`gfx-rs/wgpu#1040`](https://github.com/gfx-rs/wgpu/issues/1040)) with reliable Vulkan, DX12 (DXC), and Metal backend parity.
4. **GPU-driven skinned BLAS refit:** Bevy provides low-overhead GPU BLAS refitting for animated meshes without per-frame CPU vertex re-upload stalls.
5. **Performance gate:** A shadow-only RT pass measures `< 2.0 ms` P99 at 1080p on mid-range RT hardware (RTX 3060 / RX 6700 XT) on `oasis`, `radar`, and `fueldump` in a 32-player replay.
