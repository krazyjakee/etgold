# Texture Reuse, HD Pack, and Material Rules

## 1. Reuse Stock W:ET Textures First (Zero Copyrighted Bytes in Git)

Whenever a surface can use an original Wolfenstein: Enemy Territory texture
(wood planks, plaster walls, brick, slate roof, concrete, rusted metal,
sandbags, crates, barrels), **reference it by normalized VFS path** instead of
creating or embedding pixels:

- **Format:** lowercase, `/`-separated, **no file extension** (e.g.
  `textures/props/barrel_m01`, `textures/town_wall/town_c38a`,
  `textures/castle_wood/cwood_c10`).
- **Why extensionless?** Stock `pak0.pk3` uses `.tga` / `.jpg`, while the
  optional ETGold HD texture pack (`z_etgold_hd_v1.pk3`) replaces many of those
  exact paths with `.jpg` / `.png` / `.dds` at higher resolution. An
  extensionless VFS path matches **both** automatically!
- **HD pack & PBR sidecar priority at runtime:**
  1. When the HD pack is enabled (`<fs_homepath>/etgold-packs/etgold-hd/enabled`
     + `installed/z_etgold_hd_v1.pk3`), ETGold resolves the VFS path to the HD
     diffuse texture (and any PBR sidecars `_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`
     in `z_etgold_pbr_v1.pk3` / `z_etgold_hd_v1.pk3`).
  2. When the HD pack is disabled, ETGold resolves the exact same path from
     stock `pak0.pk3` (and synthesizes procedural multi-scale normals if visual
     enhancements are on).
  3. When no `pak0.pk3` is mounted (headless / standalone open-source testing),
     ETGold falls back cleanly to the glTF material's `baseColorFactor`,
     `roughnessFactor`, and `metallicFactor`.

### How `blender_prop_lib.py` Implements Safe Stock Reuse

1. `et_textures.py extract` copies the chosen texture into
   `/tmp/etgold-prop-cache/<prop_name>/` (preferring `z_etgold_hd_v1.pk3` if
   enabled, else `pak0.pk3`) and computes `avg_srgb` + `has_alpha`.
2. `make_vfs_material()` sets:
   - `mat.name = "<normalized/vfs/path>"`
   - `mat["etgold_vfs_texture"] = "<normalized/vfs/path>"`
   - `mat["etgold_material_source"] = "vfs"`
   - `Base Color` default = linear conversion of `avg_srgb` (accurate fallback
     and HLOD/impostor average color!)
   - Attaches the `/tmp` preview image **only** for `render_preview_sheet()`.
3. `export_glb()` calls `strip_preview_only_textures()` **before** running
   `bpy.ops.export_scene.gltf`, removing all temporary copyrighted images so the
   committed `.glb` contains **zero** copyrighted pixels.
4. `validate_prop.py` enforces this with a hard **COPYRIGHT GUARD** error if any
   VFS-referenced material ever embeds an image in a `.glb`.

## 2. Generating Original Textures (Only When Needed)

Create custom textures only when no stock W:ET texture fits (e.g., custom map
signage, unique decals, specialized weathered painted prop panels, custom
foliage cards):

- Save 100% original source textures in `maps/<map>/props/<prop>/textures/`.
- Naming:
  - `<slot>_albedo.png` — sRGB diffuse (RGBA only if `MASK` or `BLEND` alpha)
  - `<slot>_n.png` — Linear OpenGL tangent-space normal (`+X` right, `+Y` up,
    `+Z` out; flat `[128, 128, 255]`, blue channel `> 128`)
  - `<slot>_orm.png` — Linear packed glTF ORM (`R` = AO, `G` = Roughness,
    `B` = Metallic)
- Dimensions: **power-of-two**, sized to match W:ET / HD budgets:
  - Small props / decals: `256 × 256` or `512 × 512`
  - Hero / architectural textures: `512 × 512` or `1024 × 1024`
  - Never exceed `4096 × 4096` or `16 MiB` per image.
- Prefer normals baked from actual shapes or authored height, plus roughness
  and metallic masks based on material boundaries. `et_textures.py generate-pbr`
  derives relief from luminance and uses one metal value across the whole image.
  Treat its output as a draft. Use a separate output directory to protect the
  source. Its `--size` forces a square and `--seamless` blends RGB separately
  from alpha. Preserve the aspect and registration of decals and cutouts.
- Wire with `make_original_material(...)` so Blender embeds the original PBR
  maps inside the exported `.glb`.
- Declare every original material in `prop.toml` with `source = "original"` and
  document provenance (`license = "CC0-1.0"` or `"Original / ETGold"`).

### Inspect the material on the mesh

- Start with unlit albedo. Separate the dominant substrate, smaller structural
  material and occasional accent by value. Check against the palette and a
  neighboring prop. Avoid baked sun shadows and white highlights that stay
  fixed as the object rotates.
- Lay out UVs to match construction. Run grain along each beam, plank and
  handle. Keep masonry courses level across corners. Unwrap barrels and trunks
  around their axes, hide the seam and map the caps separately. Use custom UVs
  for directional surfaces where box projection stretches or rotates the motif.
  Keep texel density continuous across adjoining pieces. Offset repeated boards
  within the tile so the same knot does not appear in a row.
- Localize wear. Show rubbed edges around a latch, dark moisture near the soil
  line, or streaks running down from a fitting. Keep broad areas quiet. Check
  tiled originals in a 3×3 repeat and unique atlases with mip padding.
- Inspect in grazing light. A painted stripe should stay flat. Correct inflated
  lettering, inverted seams, plastic stone or crushed shadows at the source.
  Keep rust, paint and dirt dielectric even over a metal substrate. Use a flat
  normal or simple roughness factor where the inferred detail is misleading.
- For alpha cutouts, extend leaf colors into transparent pixels while preserving
  the clear alpha margin. Compare against light sky and dark terrain at reduced
  sizes. Repair bright fringes, disappearing stems and opaque rectangles before
  multiplying a plant across the map.

## 3. Collision Material Keywords (`col_*`)

Name each convex collision mesh node with `col_<keyword>_<part>` (or `col_<part>`
for default stone/concrete):

| Prefix | Surface Flags (`etgold-physics`) | Use For |
| :--- | :--- | :--- |
| `col_` | Default concrete/stone + `SURF_NODRAW` | Masonry, concrete, bunkers, boulders |
| `col_wood_` | `SURF_WOOD \| SURF_NODRAW` | Crates, planks, barns, tree trunks, posts |
| `col_metal_` | `SURF_METAL \| SURF_NODRAW` | Barrels, girders, railings, machinery, vehicles |
| `col_roof_` | `SURF_ROOF \| SURF_NODRAW` | Pitched roof slabs, awnings |
| `col_ladder_` | `SURF_LADDER \| SURF_NODRAW` | Climbable watchtower/wall ladders |
| `col_rubble_` | `SURF_RUBBLE \| SURF_NODRAW` | Rocks, rubble piles, ruins |
| `col_glass_` | `SURF_GLASS \| SURF_NODRAW` | Glass panes |
| `col_grass_` / `col_gravel_` / `col_snow_` | Matching footstep surface | Grounded berms, sandbags, snowdrifts |
