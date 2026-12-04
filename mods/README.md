# ETGold mod packs

A **mod pack** is a set of editable sources under `mods/<pack>/` that `etgold-modkit` builds
into one versioned `.pk3` for game servers to serve. The repository holds only sources (GLB
models, text files, textures with a compatible licence); `*.md3` and `*.pk3` are generated at
build time and never committed.

> Building a full **ETGold World (`.egw`)** map with heightfield terrain, TrenchBroom brushwork,
> glTF props, and scatter rules? See the **[ETGold World Authoring Guide](../docs/modding/world-authoring.md)**
> (`etgold-modkit init-world`, `terrain-preview`, `validate`, `build --loose --watch`).

```
mods/
  README.md               # this file
  <pack>/
    pack.toml             # manifest (below)
    CREDITS.md            # optional; copied to the pk3 root
    src/
      models/...          # *.glb sources, converted to .md3 by [[model]] entries
      models/players/...  # .skin overrides (copied verbatim)
      scripts/*.shader    # hand-written shaders (copied verbatim)
      scripts/*.etgfx     # etgold-only effect scripts (copied verbatim)
```

## Tiers

1. **Tier 1: standard pk3 overrides.** Models, skins, shaders and textures that replace or add
   stock paths. They work on stock ET:Legacy (and W:ET 2.60b) clients as well as etgold, so
   the output must respect the old engine's limits: TGA/JPG textures (2.60b has no PNG
   loader), power-of-two texture sizes, and the 2.60b MD3 limits (below).
2. **Tier 2: etgold-only scripts.** `.etgfx` effect scripts that only etgold reads. ET:Legacy
   and 2.60b ignore unknown files, so a pack can mix both tiers safely.

## Building

```sh
cargo run -p etgold-modkit -- build mods/<pack> --out dist/
```

This writes `dist/<name>_v<version>.pk3` and prints its path. Several pack directories may be
given at once. Diagnostics go to stderr (`RUST_LOG=debug` for more). Builds are
deterministic: unchanged sources give a byte-identical pk3.

What goes into the pk3:

- every `[[model]]` GLB, converted to an MD3 at its `out` path, plus one texture per surface
  (`<shader>.tga` or `.jpg`) and one shader per surface in a generated
  `scripts/<pack name>.shader`;
- every other file under `src/`, copied verbatim to the same relative path (hidden files and
  `.glb` / `.gltf` / `.blend` authoring sources are skipped; `.png` files are copied with a
  warning because 2.60b cannot load them);
- `CREDITS.md` next to `pack.toml`, at the pk3 root.

Two files that map to the same pk3 path (compared case-insensitively, like the game's
filesystem) fail the build, as do models that break a format limit. The exception is one
source standing in for several stock models: `[[model]]` entries that share `src` and
`shader_prefix` produce identical textures and shaders, which are stored once.

CI builds every `mods/*/pack.toml` and uploads the pk3s as workflow artifacts; tagged releases
attach them to the GitHub release.

## Installing on a server

Copy the pk3 into the server's `fs_game` directory, e.g. `legacy/` for ET:Legacy (or `etmain/`
for a stock server), and restart the map. Clients download it like any other pk3 (enable
`sv_allowDownload` / `sv_wwwBaseURL` as usual).

Name packs with a `zz_` prefix: pk3s load in alphabetical order and later files override
earlier ones, so `zz_*` loads after `legacy_v*.pk3` (and `pak*.pk3`) and its overrides win.

Bump `version` whenever the content changes. W:ET caches downloads by file name, so changed
content must ship under a new name (`<name>_v<version>.pk3`); remove the old file from the
server.

## `pack.toml` reference

```toml
[pack]
name = "zz_etgold_xmas"   # ASCII letters, digits, '_' or '-'
version = 1               # pk3 file is <name>_v<version>.pk3

[[model]]                 # repeat per model
src = "src/models/present.glb"                    # relative to the pack directory
out = "models/multiplayer/medpack/medpack.md3"    # MD3 path inside the pk3
shader_prefix = "models/etgold_xmas/present"      # shader/texture name (no extension)
fit_width = 26.0          # optional: widest horizontal (X/Y) extent, in game units
fit_height = 12.0         # optional: vertical (Z) extent, in game units
face = "+X"               # optional: source forward axis (default "+X")
rotate_z_deg = 0.0        # optional: extra yaw, degrees, counter-clockwise from above
offset = [0.0, 0.0, 0.0]  # optional: translation in game units, applied last
texture_format = "tga"    # optional: "tga" (default, keeps alpha) or "jpg"
surface_name = "helmet"   # optional: MD3 surface name (single-surface models only)
skin_shaders = ["models/players/temperate/axis/medic/helmet"]  # optional, see below
```

### Coordinates and transform

glTF is `+Y` up; id Tech 3 is `+Z` up with `+X` forward and `+Y` left. The GLB is first
converted with `(x, y, z) -> (x, -z, y)`, the exact inverse of Blender's glTF export, so a
model modelled in Blender in game axes (`+X` forward, `+Z` up) comes out unchanged. Then, in
order:

1. **`face`** turns the source's forward axis to `+X`. It names a glTF axis: `"+X"`, `"-X"`,
   `"+Z"` (glTF's own front, which is Blender's `-Y` front view) or `"-Z"`.
2. **`rotate_z_deg`** adds a yaw.
3. **Fit**, measured on the rotated bounds and scaled about the origin: `fit_width` alone or
   `fit_height` alone scale uniformly; both together scale X/Y by the width factor and Z by
   the height factor. Neither keeps 1 glTF unit = 1 game unit.
4. **`offset`** translates.

The origin is not moved, so author props with the origin where the stock model has its own
(for most pickups: centred on the base).

### Surfaces, textures and shaders

Primitives sharing a glTF material become one MD3 surface named after the material
(lowercased, non-alphanumerics replaced by `_`); these are the names `.skin` files refer to.
A model with a single surface uses `shader_prefix` as its shader; with several, each surface
uses `<shader_prefix>_<surface>`. The material's base-colour texture is exported to
`<shader>.tga` (or `.jpg`) with the base-colour factor baked in, resized to the nearest
power of two (at most 1024); an untextured material gets a small solid-colour texture. Each
shader is lightgrid-lit (`rgbGen lightingDiffuse`); `doubleSided` adds `cull disable`,
`alphaMode` MASK adds `alphaFunc GE128` and BLEND adds an alpha blend.

Nodes named `tag_*` become MD3 tags (origin and axes, in game axes).

### Replacing a skinned stock model

Some stock models are drawn through a `.skin` file (player heads, helmets, caps), which maps
each **surface name** to a shader and overrides the shader stored in the MD3. A replacement
must therefore use the surface name the stock skins expect (`surface_name`) and define the
shader names they assign (`skin_shaders`, each emitted with this model's texture). Otherwise
stock ET:Legacy and 2.60b clients draw it with the default texture (an orange-and-black box).
Stock skins name plain images rather than script shaders, so a shader of the same name in the
pack takes priority without copying any stock file. Both fields need a single-surface model.

### MD3 limits

Generated MD3s target the W:ET 2.60b renderer, the strictest supported one, and the build
fails with a clear error if a model exceeds them:

| Limit | Value | Source |
| --- | --- | --- |
| Vertices per surface | 1024 | `SHADER_MAX_VERTEXES 1025` (`qfiles.h`), `>=` check in `RB_CheckOverflow` |
| Triangles per surface | 2049 | `SHADER_MAX_INDEXES 6 * 1025` (`qfiles.h`), same check |
| Surfaces per model | 32 | `MD3_MAX_SURFACES` (`qfiles.h`) |
| Tags | 16 | `MD3_MAX_TAGS` (`qfiles.h`) |
| Coordinates | -512 to 511.98 units | `i16` positions in 1/64 units (`MD3_XYZ_SCALE`) |
| Names and paths | 63 bytes | `MAX_QPATH 64` |

ET:Legacy raises the per-surface limits to 9999 vertices and 19999 triangles, but packs stay
within the 2.60b limits so they also work there. Split large meshes into several materials
(surfaces) to stay under the per-surface limits.
