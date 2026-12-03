# Authored PBR Sidecar Pipeline & 6-Map Rollout Plan (#16)

This document specifies ETGold's authoring, validation, VRAM budgeting, `sv_pure 1` isolation,
and 6-map rollout plan for optional authored PBR sidecar packs (`z_etgold_pbr_v1.pk3`), starting
with the **Würzburg Radar (`radar`)** pilot.

---

## 1. Cosmetic Sidecar Isolation (`sv_pure 1` Safe)

Authored PBR sidecars are strictly cosmetic and live outside `etgold_vfs::Vfs`:

1. **Loose developer overrides (highest precedence):** `<fs_homepath>/etgold_pbr/<path><suffix>.<ext>`
2. **Optional PBR sidecar pack:** `<fs_homepath>/etgold-packs/etgold-pbr/installed/z_etgold_pbr_v1.pk3`
3. **Optional HD pack PBR sidecars (lowest `.pk3` precedence, when HD pack is enabled):**
   `<fs_homepath>/etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3`

`CosmeticSidecarPacks` (`crates/etgold-client/src/render/visual_lab/assets/sidecar.rs`) indexes
only recognized sidecar image suffixes (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`). Diffuse textures,
shaders, scripts, and `..` traversal paths are ignored at index time and never enter `sv_pure 1`
checksums (`sv_referencedPaks`).

- Runtime toggle: `r_expPbrSidecars` (default `1` in `EtGold` preset, `0` in `Classic`).
- Pack toggle/download plumbing: `crates/etgold-client/src/ui/hd_textures.rs` (`PbrPackConfig`).
- Clean fallback: removing or disabling `z_etgold_pbr_v1.pk3` reverts all materials cleanly to
  ETGold's procedural multi-scale PBR generator (`r_expMultiScaleNormals`, `r_expPom`).

---

## 2. Naming, Extensions, and Channel Conventions

Every sidecar matches the normalized base VFS texture path (lowercase, `/`-separated, no extension)
plus one of the six allowed suffixes and a supported image extension (`.png` > `.tga` > `.jpg` >
`.dds`, max `4096 × 4096`, max `64 MiB` raw file size):

| Suffix | Channel Layout | Color Space | GPU Target / Notes |
| :--- | :--- | :--- | :--- |
| `_n` | RGB tangent-space normal (`+X` right, `+Y` up, `+Z` out; flat `[128, 128, 255]`) | Linear | BC5 / `Rgba8Unorm`; blue channel predominantly `> 128` |
| `_r` | `R` = perceptual roughness (`0.0` mirror .. `1.0` matte) | Linear | BC4 / composed into ORM `G` |
| `_m` | `R` = metallic mask (`0.0` dielectric, `0.85–1.0` bare metal) | Linear | BC4 / composed into ORM `B`; triggers `Q3_META_BAKED_METAL` |
| `_h` | `R` = normalized surface height for Parallax Occlusion Mapping (`r_expPom`) | Linear | BC4 / `R8Unorm` |
| `_ao` | `R` = indirect ambient occlusion (applied to IBL/indirect light only) | Linear | BC4 / `R8Unorm`; overrides `_orm` `R` when both exist |
| `_orm` | Packed glTF ORM: `R` = AO, `G` = Roughness, `B` = Metallic, `A` = `255` | Linear | BC7 / `Rgba8Unorm` |

**Authoring rules:**
- **Zero copyrighted base assets:** Never place base-game diffuse `.tga`/`.jpg` textures or
  `.shader` files inside a PBR sidecar directory or `.pk3`. Only sidecar maps and root
  `CREDITS.md` / `README.md` documentation are permitted.
- **Power-of-two & aspect match:** Sidecars must have power-of-two dimensions (`1..=4096`) and
  match the aspect ratio of the corresponding base diffuse texture (1:1 or 1:2 power-of-two step).
- **Explicit metal/roughness masks:** Use `_m` (or `_orm` `B`) to isolate bare steel, rivets, and
  hinges (`0.85–1.0`) while keeping painted armor/panels dielectric (`0.0`) so lightmapped
  surfaces do not darken incorrectly.

---

## 3. VRAM & Download Budget Rules

Budgets are sized for ETGold's 2012 `Low` hardware baseline (`1 GB` VRAM, e.g. GeForce GTX 650 /
Radeon HD 7750) alongside BSP geometry, lightmaps, deluxemaps, and HD diffuse textures:

| Scope | Estimated BC VRAM Cap (with mipmaps) | Uncompressed RGBA Cap | Compressed `.pk3` Target |
| :--- | :--- | :--- | :--- |
| **Pilot (`radar` only)** | `<= 64 MiB` | `<= 160 MiB` | `<= 40 MiB` |
| **Full 6-map `z_etgold_pbr_v1.pk3`** | `<= 256 MiB` | `<= 512 MiB` | `<= 150 MiB` |

Resolution guidelines:
- Hero metal and wet-road shaders (`radar_dish`, `road_bigpuddle`, `road_puddle1`): `1024 × 1024`
  (or 1:1 with the HD diffuse pack).
- Secondary stone masonry, concrete, and wood planks: `512 × 512`–`1024 × 1024`.
- Prefer packed `_orm` + `_n` (+ `_h` only on POM-eligible masonry/cobble) to minimize texture slots
  and archive size.

---

## 4. Offline Validation & Packaging (`etgold-modkit`)

`crates/etgold-modkit/src/pbr.rs` provides offline validation (`validate_pbr_sidecar_dir`) and
deterministic packaging (`build_pbr_sidecar_pk3`):

- Enforces allowed suffixes (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`) and rejects any base diffuse
  textures, shaders, scripts, or duplicate `(base_texture, suffix)` channels.
- Decodes every texture with bounded limits (`<= 4096 × 4096`, `<= 64 MiB`), verifies power-of-two
  dimensions, and checks aspect ratio against an optional `reference_diffuse_dir`.
- Verifies `_n` normal maps have tangent-space `+Z` orientation (blue channel predominantly `> 128`).
- Computes total uncompressed RGBA footprint and estimated BC4/BC5/BC7 VRAM (with `4/3` mip chain)
  against `PbrValidationConfig` caps.
- Emits a reproducible, byte-identical deflate `.pk3` (`z_etgold_pbr_v<N>.pk3`) sorted by entry
  path with fixed timestamps.

---

## 5. Würzburg Radar Pilot & 6-Map Rollout Plan

### Phase 1 — Pilot: Würzburg Radar (`radar`)

`radar` is the pilot benchmark because one compound tests four contrasting material archetypes:

1. **Bare & weathered steel:** Both radar dishes, trusses, and wheel hubs (`_m` bare-metal mask,
   roughness `0.20–0.55`, painted panels dielectric `metallic = 0`).
2. **Wet road & puddles:** `textures/radar/road`, `road_bigpuddle`, `road_puddle1` (low puddle
   roughness `0.06–0.22` paired with rough aggregate asphalt normals).
3. **Rough stone & masonry:** Compound retaining walls (`roughness = 0.84–0.96`, `metallic = 0`,
   deep mortar `_n` + `_h` + indirect `_ao`).
4. **Painted wood & watchhouse structures:** Watchhouse planks, wooden platforms, gazebo roof
   (`roughness = 0.65–0.85`, wood grain `_n`).

Iterate locally with loose files under `<fs_homepath>/etgold_pbr/` and capture deterministic A/B
sheets with:

```bash
scripts/scene.sh scenes/examples/radar_pbr_pilot.toml --sheet
```

**Pilot exit criteria:**
- `00_classic` / `01_procedural` / `02_sidecars` A/B contact sheet confirms sky/lamp reflections
  traveling across bare radar steel, specular breakup across wet road puddles, and matte non-plastic
  stone masonry.
- `validate_pbr_sidecar_dir` passes within the `64 MiB` pilot BC VRAM budget.
- Moving-camera review verifies temporal specular stability without shimmer.

### Phases 2–6 — Remaining Stock Maps

Once the Würzburg Radar pilot passes sign-off, apply the same pipeline and budget caps across the
remaining five stock maps and publish `z_etgold_pbr_v1.pk3`:

| Order | Map | Primary Material Focus |
| :--- | :--- | :--- |
| 1 *(Pilot)* | `radar` | Bare/painted steel dishes, wet asphalt & puddles, rough stone, painted wood |
| 2 | `oasis` | Sunlit sandstone masonry, mortar POM (`_h`), plastered arches, water basin |
| 3 | `goldrush` | Cobblestone roads, bank marble/trim, armored Jagdpanther steel, timber crates |
| 4 | `fueldump` | Snow-dusted concrete, fuel depot pipes/tanks, rusted steel bridge, mud tracks |
| 5 | `battery` | Coastal bunker concrete, wet cliff rock, weathered naval gun steel, boardwalks |
| 6 | `railgun` | Alpine snow/rock, industrial railcar steel, station timber, wet ballast |
