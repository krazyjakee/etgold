# Optional `.glb` model overrides

ETGold can render a self-contained binary glTF (`.glb`) file shipped beside an `.md3` or `.mdc`
static prop in a `.pk3`. ET:Legacy and ET 2.60b ignore `.glb` files and keep drawing the `.md3`
or `.mdc`, so one server or mod pack can deliver higher-fidelity PBR props to ETGold players while
staying fully compatible with stock clients.

| Content | ETGold | ET:Legacy / 2.60b |
|---|---|---|
| `models/.../medpack.md3` (or `.mdc`) | fallback / gameplay bounds & tags | rendered |
| `models/.../medpack.glb` | rendered when `cl_modelOverrides 1` | file ignored |

## Resolution and priority rules

When ETGold loads a static `.md3` or `.mdc` prop (`path.md3` / `path.mdc`), it checks for the
sibling `path.glb` in the active VFS layers:

1. **Same or higher search priority wins:** `path.glb` is used only if it lives in an active layer
   at the **same or higher** W:ET search priority than the resolved `path.md3` / `path.mdc` (or
   when neither `.md3` nor `.mdc` exists).
2. **Never shadows a higher-priority MD3/MDC:** if a higher-priority pak (such as a server or map
   override) ships `path.md3` or `path.mdc`, a lower-priority `path.glb` is ignored.
3. **`sv_pure 1`:** only pure-listed `.pk3` archives in `sv_paks` (in server precedence order) are
   considered. Loose files, unlisted local `.pk3`s, and quarantined `dlcache` archives are ignored.
4. **Comparison toggle (`cl_modelOverrides`):** archived cvar, default `"1"`. Set
   `cl_modelOverrides 0` in the console to disable `.glb` overrides immediately and render the
   underlying `.md3`/`.mdc` props for side-by-side comparison.

## Scope and presentation-only rule

- **Static props only:** single-frame `.md3`/`.mdc` props (`misc_gamemodel`, dropped items such as
  medpacks/ammo packs, supply cabinets, static movers/props) are eligible.
- **Excluded:** skeletal characters (`.mdm`/`.mdx`/`.mds`) and multi-frame animated `.md3`/`.mdc`
  models (`frames.len() > 1`) are never overridden.
- **Presentation only:** gameplay never changes. Collision, bounding radii, and `tag_*` attachment
  poses continue to come from the `.md3`/`.mdc` whenever one exists. A `.glb`'s `tag_*` nodes and
  bounds are used only when no `.md3`/`.mdc` is present.

## Coordinate system

`.glb` files follow standard glTF 2.0 coordinates (right-handed, `+Y` up, CCW front faces, top-left
UV origin). ETGold converts positions, normals, and `tag_*` nodes into id Tech 3 `+Z`-up space
with `(x, y, z) -> (x, -z, y)` — the exact inverse of Blender's glTF exporter for Z-up assets, so a
prop authored in Blender in id Tech 3 axes (`+X` forward, `+Y` left, `+Z` up) imports at the exact
same orientation and scale as its `.md3`.

## Materials, `.skin`, `customShader`, and `remapShader`

### What applies

- **glTF 2.0 PBR materials:** `baseColorFactor`, embedded sRGB `baseColorTexture`,
  `metallicFactor`, `roughnessFactor`, embedded linear `metallicRoughnessTexture` (`G` = roughness,
  `B` = metallic), embedded linear OpenGL tangent-space `normalTexture`, embedded linear
  `occlusionTexture` (`R` channel), `emissiveFactor` + embedded sRGB `emissiveTexture`,
  `alphaMode` (`OPAQUE`, `MASK` with `alphaCutoff`, `BLEND`), and `doubleSided`.
- **ETGold lighting integration:** GLB PBR materials wrap Bevy's `StandardMaterial` inside
  `Q3EnhancedMaterial` (`plain_q3_material`), so they receive BSP directional lightgrid lighting,
  global fog, and Classic preset SDR grading.
- **`.skin` overrides:** if a `.skin` entry's surface name matches a primitive's glTF **material
  name**, **mesh name**, or **node name** (checked in that order, case-insensitively), that
  primitive uses the `.skin`'s Q3 shader/texture instead (including `surfaceparm nodraw` hiding).
- **`customShader`:** entity custom shader overrides (for example `textures/sfx/construction`
  blueprint stages) replace GLB surface materials.
- **`remapShader`:** if a glTF material's `name` matches an ET shader name (for example
  `models/multiplayer/medpack/medpack`), server `remapShader` commands targeting that shader swap
  and revert the GLB surface cleanly.

### What does not apply

- Q3 `.shader` multi-stage effects (`tcMod`, `rgbGen`, `animMap`, `deformVertexes`, additive glow
  layers) are not applied to GLB-native PBR materials unless the surface is overridden by `.skin`,
  `customShader`, or `remapShader`.
- External URI buffers or images (all geometry and textures must be embedded in the `.glb` `BIN`
  chunk).
- Sparse accessors, non-triangle primitives (points/lines are skipped), glTF animations, skinning,
  and morph targets.
- Automatic `_1`/`_2` LOD chains (a `.glb` override renders as a single LOD).

## Untrusted input limits and fallback

All `.glb` files are treated as untrusted input and parsed with hard caps
(`GlbLimits::runtime_prop()`):

| Limit | Value |
|---|---|
| `.glb` file size | 32 MiB |
| Total vertices | 65,536 |
| Total triangle indices | 262,144 |
| Primitive instances | 256 |
| Scene node visits | 4,096 |
| Single embedded image | 16 MiB (max 4096×4096 decoded) |
| Total embedded images | 32 MiB |

If an eligible `.glb` fails to parse or exceeds any cap, ETGold logs a warning (`tracing::warn!`)
and falls back to the `.md3`/`.mdc`. If that also fails (or is absent), ETGold draws the standard
missing-model `"ERROR"` marker (#27).
