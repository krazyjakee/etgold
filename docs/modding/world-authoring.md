# ETGold World (`.egw`) Community Mapping Guide

This guide walks through creating, iterating on, validating, and shipping an **ETGold World** (`.egw`) map pack using **Blender / Gaea / QGIS**, **TrenchBroom**, and **`etgold-modkit`**.

Classic `.pk3` model/texture override packs are documented in [`mods/README.md`](../../mods/README.md).

For a complete, copy-pasteable non-Rust example exercising every `.egw` feature end-to-end (`pack.toml`, TrenchBroom `.map`, heightfields/splats/ORM, `col_*`/`col_clip_*` `.glb` props, grass, water, 3D skybox, probes, territories, objectives, custom vehicles, inline brush movers, and baked `.egwnav`), see [`maps/reference_outpost/`](../../maps/reference_outpost/).

For large-scale `.egw` map quality standards (horizon oceans, sky matching, shared biome palettes, multi-tier vegetation stratification, heightfield grounding, zero-hole tunnel cutouts, and anti-Z-fighting/normal QA), see [`docs/modding/large-map-qa.md`](./large-map-qa.md).

---

## 1. Quickstart (5 Minutes)

Scaffold a complete, buildable starter world project:

```sh
cargo run -p etgold-modkit -- init-world ./my_first_map
```

This creates:

```text
my_first_map/
  pack.toml                             # World manifest ([pack], [world], [world.heightmap], materials)
  CREDITS.md                            # Attribution file copied to the .pk3 root
  maps/my_first_map.map                 # Starter TrenchBroom map (spawns, vehicle, wall brush, prop, light)
  terrain/heightmap.png                 # 16-bit grayscale PNG heightmap
  terrain/splat.png                     # RGBA terrain material splat mask
  src/models/props/starter_crate.glb    # Starter glTF 2.0 prop with a convex col_wood_crate hull
```

Validate budgets and asset references, build a `.pk3`, or build directly to a loose directory:

```sh
# Validate manifest, asset references, and engine budgets
cargo run -p etgold-modkit -- validate ./my_first_map

# Build dist/my_first_map.pk3 for distribution
cargo run -p etgold-modkit -- build ./my_first_map --out ./dist

# Fast-iteration loose build (skips ZIP compression and unchanged files)
cargo run -p etgold-modkit -- build --loose /tmp/etgold_dev/etmain ./my_first_map

# Watch mode: automatically rebuild loose output when you save in TrenchBroom or Blender
cargo run -p etgold-modkit -- build --loose /tmp/etgold_dev/etmain --watch ./my_first_map
```

Test locally in `etgold-client` using an isolated `fs_homepath` (never touch your production install); pass `--et-dir <path>` to point at a base W:ET installation containing `etmain/pak0.pk3` if it is not auto-detected:

```sh
cargo run -p etgold-client -- --et-dir /path/to/et +set fs_homepath /tmp/etgold_dev --map my_first_map
```

---

## 2. TrenchBroom Setup

ETGold ships a ready-to-use TrenchBroom game configuration under [`tools/trenchbroom/ETGold/`](../../tools/trenchbroom/ETGold/):

- `GameConfig.cfg` — Quake 3 / Valve 220 brush formats, `±65,536` soft map bounds, and visual transparency tags for `col_*`, `common/caulk`, `common/clip*`, `trigger_*`, and `territory_*`.
- `ETGold.fgd` — Entity definitions for `worldspawn`, spawns, `misc_gltf_prop`, `misc_gamemodel`, `misc_bsp_prefab`, `vehicle_spawn`, `egw_objective`, `misc_mg42`, `misc_cabinet_*`, `light`, `target_speaker`, `target_location`, `misc_commandmap_marker`, inline `func_*` / `trigger_*` / `target_*` entities, compiler volumes (`func_terrain_cutout`, `func_portal_area`, `func_interior_probe`), and `territory_*` volumes.

### Installing into TrenchBroom

1. Copy the `tools/trenchbroom/ETGold` folder into TrenchBroom's user `games/` directory:
   - **Linux:** `~/.TrenchBroom/games/ETGold/`
   - **macOS:** `~/Library/Application Support/TrenchBroom/games/ETGold/`
   - **Windows:** `%APPDATA%\TrenchBroom\games\ETGold\`
2. Restart TrenchBroom and open **Preferences -> Games -> ETGold**.
3. Set the **Game Path** to a directory containing an `etmain/` folder with your stock W:ET `pak0.pk3` (and optionally your loose `--loose` output directory).
4. Open `maps/<your_map>.map` using the **ETGold** game profile (`Quake3` or `Quake3 (Valve)` format).

---

## 3. Coordinate System & Engine Budgets

All gameplay, physics (`bg_pmove` / `vmove`), BSP/EGW collision, and TrenchBroom coordinates use **id Tech 3 right-handed `+Z`-up**:

- **Axes:** `+X` east/forward, `+Y` north/left, `+Z` up.
- **Scale:** `32` Quake units ≈ `1` meter (a standing player is `72` units tall, `36 × 36` units wide).
- **Recommended world bounds:** `±40,000` units (~2.5 km × 2.5 km) for optimal `f32` precision.
- **Hard world bounds:** `±65,536` units (enforced on every tile, brush, instance, and territory).

| Budget | Hard Cap | Notes |
| --- | ---: | --- |
| Heightfield tiles | `256` | Up to `16 × 16` tiles (`MAX_EGW_TILES`) |
| Per-tile resolution | `2..=1025` | Samples per axis (`MAX_EGW_TILE_RESOLUTION`) |
| Static prop instances | `32,768` | Combined manual + `.map` + `[[world.scatter]]` (`MAX_EGW_INSTANCES`) |
| Convex collision brushes | `65,536` | Worldspawn + compiled `col_*` prop hulls + inline brushes (`MAX_EGW_BRUSHES`) |
| Inline brush submodels (`*N`) | `1,024` | `func_*`, `trigger_*` brush entities (`MAX_EGW_INLINE_MODELS`) |
| Territory regions | `128` | `MAX_EGW_TERRITORIES` |
| `.egw` manifest size | `32 MiB` | TOML text (`MAX_EGW_MANIFEST_BYTES`) |
| `.egwbin` sidecar size | `256 MiB` | Binary instances + collision brushes (`MAX_EGWBIN_BYTES`) |

Run `etgold-modkit validate <pack_dir>` at any time to print your current utilization against every cap.

### Compiled Manifest Layout (`.egw` + `.egwbin` Sidecar)

`etgold-modkit build` (with or without `--loose`) writes a world's manifest as two files:

- `maps/<map>.egw`: the TOML manifest (entities, tiles, materials, grass, territories, sun,
  inline models and so on), with `instances` and `collision_brushes` left empty.
- `maps/<map>.egwbin`: a compact little-endian binary sidecar (`EGWB` magic, version `1`) that
  holds every prop instance and world collision brush. It has a model-path string table, then
  fixed-size instance records (48 bytes + 8 per LOD), then brush records (32 bytes + 20 per
  plane). A box brush costs about 150 bytes instead of about 1.35 KB of TOML. The authoritative
  layout is documented in `crates/etgold-bsp/src/egw/binary.rs`.

The client and server load both through the same loader (`EgwManifest::load_from_vfs`), so every
system sees the full arrays. The sidecar is untrusted input: every count is checked against the
caps above and against the bytes left in the file, and malformed sidecars are rejected without
panicking.

Hand-written and older community packs that keep `instances` / `collision_brushes` inline in the
TOML still load unchanged. If a map ships both, the loader **merges** them: sidecar entries come
first and TOML-inline entries are appended after them, so `.egwsurf` brush indices compiled
against the sidecar stay valid. The merged totals must still fit `MAX_EGW_INSTANCES` /
`MAX_EGW_BRUSHES`. Always ship the `.egw` and its `.egwbin` together in the same `.pk3`.

---

## 4. Terrain Authoring (16-Bit Heightmaps, Splat Masks & Preview)

### Heightmap Formats & Orientation

`etgold-modkit` imports **16-bit grayscale PNG** (`.png`) and **raw little-endian 16-bit** (`.r16`) heightmaps exported from Blender, Gaea, World Machine, or QGIS:

- Sample `0` maps to `min_z`; sample `65535` maps to `max_z` (must satisfy `min_z < max_z`).
- Row `0` maps to `origin_xy[1]` (`min_y`) and row `H - 1` maps to `origin_xy[1] + size` (`max_y`), matching `EHF1` tiles, splat UVs, and scatter masks.

### Option A: Single-Image `N × N` Auto-Slicing (`[world.heightmap]`)

Author one large heightmap and optional RGBA splat mask; `etgold-modkit` slices them into an `N × N` grid of seamless `EHF1` tiles, **duplicating shared border samples** so adjacent tiles stitch with zero cracks:

```toml
[world.heightmap]
image = "terrain/valley_2049.png"   # 2049x2049 -> exact 4x4 grid of 513x513 tiles (or resampled)
origin_xy = [-16384.0, -16384.0]
world_size = 32768.0                # or specify tile_size = 8192.0
tiles_per_side = 4                  # alias: grid = 4
min_z = -256.0
max_z = 2048.0
tile_resolution = 257               # optional override (2..=1025)
splat_image = "terrain/splat.png"   # auto-sliced into maps/<map>/splat_0.tga .. splat_15.tga
material_layers = ["terrain/dirt", "terrain/grass", "terrain/rock", "terrain/gravel"]
```

### Option B: Explicit Per-Tile List (`[[world.tiles]]`)

For custom tile layouts, mix `.png`, `.r16`, pre-encoded `.ehf`, `flat_height`, or inline `samples`:

```toml
[[world.tiles]]
origin_xy = [-4096.0, -4096.0]
tile_size = 4096.0
heightmap = "terrain/tile_sw.r16"   # or height_file = "terrain/tile_sw.ehf", or flat_height = 0.0
min_z = -64.0
max_z = 512.0
splat_path = "maps/my_map/splat_0.tga"
material_layers = ["terrain/dirt", "terrain/grass", "terrain/rock", "terrain/gravel"]
# Optional per-channel SURF_* override (omitted channels inherit from [[world.materials]]):
# layer_surface_flags = ["dirt", "grass|landmine", "rock", "gravel"]
```

### Terrain Materials, ORM Maps, Surface Flags & Tiling (`[[world.materials]]`)

Each name in `material_layers` refers to a `[[world.materials]]` entry. The renderer tiles each layer's albedo, normal, and optional ORM (`R = AO`, `G = roughness`, `B = metallic`) maps across the ground in world space, and physics/audio inherit per-splat-layer footsteps and impact sounds from `surface_flags`:

```toml
[[world.materials]]
name = "terrain/gravel"
fallback_path = "textures/temperate_sd/rock_graynoise"   # image path, stock texture or Q3 shader
normal_fallback_path = "textures/terrain/gravel_n.png"   # optional normal map
orm_ktx2_path = "textures/terrain/gravel_orm.ktx2"       # optional BC7/KTX2 packed ORM map
orm_fallback_path = "textures/terrain/gravel_orm.png"    # optional TGA/PNG/JPG ORM or roughness map
surface_flags = "gravel"                                  # bitmask, flag name, or list of names
uv_world_size = 224.0                                     # optional: units per texture repeat
```

- **`orm_ktx2_path` / `orm_fallback_path`** bind per-layer ambient occlusion (`R`), roughness (`G`), and metallic (`B`) textures (or a grayscale roughness fallback) on the terrain GPU material. Both paths are validated against packaged `src/` files (or `allow_stock_paths`).
- **`surface_flags`** sets id Tech 3 `SURF_*` flags for footsteps, bullet impacts, and mineable ground on `[world.heightmap]`, `[[world.tiles]]`, and `[[world.materials]]`. It accepts a `u32` bitmask (e.g. `0x00080000`), a flag name or `|`-separated expression (e.g. `"grass|landmine"`), or an array (e.g. `["grass", "landmine"]`). Supported names (case-insensitive, optional `SURF_` prefix): `"grass"`, `"gravel"` / `"dirt"` / `"sand"` / `"mud"`, `"rock"` / `"stone"` / `"rubble"`, `"snow"`, `"wood"`, `"metal"`, `"glass"`, `"roof"`, `"carpet"`, `"splash"` / `"water"`, `"slick"` / `"ice"`, `"ladder"`, `"landmine"`, `"nodamage"`, `"noimpact"`, `"nomarks"`, `"nodraw"`, `"nosteps"`, `"nonsolid"`, and `"none"` / `"default"` / `"concrete"` (`0`).
- **Per-layer surface flags (`layer_surface_flags`):** When any material referenced by a tile's `material_layers` specifies a non-zero `surface_flags`, `etgold-modkit` automatically populates the compiled tile's `layer_surface_flags` from those materials so grass, gravel, snow, and rock channels produce distinct footsteps and impact effects. Explicit `layer_surface_flags` on `[[world.tiles]]` override matching channel indices (including `"none"` / `0`), while remaining channels inherit from `[[world.materials]]`.
- **`uv_world_size`** is how many Quake units one copy of the texture covers. If you leave it out, the renderer uses about `384`, which looks soft at eye level for a 512² texture (about 1.3 texels per unit). For stock ET sharpness, use about 2 texels per unit: `256` for a 512² texture, `512` for a 1024² texture. Smaller values are sharper but shrink the texture's features and make the repeat easier to spot from the air. Iron Valley uses `256` for dirt, grass and rock, and `224` for road gravel.
- Valid range: `32` to `4096`. `etgold-modkit validate` rejects other values.
- Each splat layer has its own size, so layers with different scales can blend on the same tile.
- Up close the terrain shows only the sharp texture. From about `200` units away, a larger rotated copy of the texture fades in (fully in by about `2,000` units) to hide repeats in the distance.

### TrenchBroom Terrain Preview `.glb`

Generate a combined multi-tile glTF 2.0 proxy mesh aligned with id Tech 3 / TrenchBroom coordinates:

```sh
cargo run -p etgold-modkit -- terrain-preview ./my_first_map \
  --out ./my_first_map/src/models/terrain_preview.glb \
  --resolution 129
```

Load it in TrenchBroom as a reference prop at `origin "0 0 0"` while placing buildings, roads, and cover (remove or keep it out of `pack.toml` / `maps/*.map` before final release so it isn't rendered on top of the real heightfield).

---

## 5. Prop Authoring in Blender (`.glb`, PBR vs Q3 Shaders, `col_*` Collision)

Runtime world props are standard binary **glTF 2.0 (`.glb`)** files placed under `src/models/...`. Blender's `.blend` and `.blend1` files under `src/` are automatically excluded from `.pk3` builds.

### Axes & Scale

Model in Blender using id Tech 3 axes (`+X` forward, `+Y` left, `+Z` up, `1` Blender unit = `1` Quake unit, so a `2 m` door is `64` units tall) and export with Blender's default glTF `+Y Up` enabled. ETGold applies the exact inverse `(x, y, z) -> (x, -z, y)` on load.

### Materials: Embedded PBR vs Stock Q3 Shaders

- **Embedded PBR textures:** Author standard Principled BSDF materials (albedo, metallic/roughness, normal) and embed textures in the `.glb`.
- **Stock W:ET textures on `.glb` meshes:** Name a material after a stock VFS texture or shader (extensionless, e.g. `textures/town_wall/town_c38a`). It renders through that Q3 shader (or the HD pack when enabled) without embedding copyrighted pixels. Distant HLOD cluster proxies and impostors take their colour from the resolved texture's average, so the material's `baseColorFactor` only matters as a fallback when `pak0.pk3` is missing.
- **Stock W:ET `.md3` / `.mdc` models:** Enable `allow_stock_models = true` (or add explicit prefixes to `allow_stock_paths`) under `[world]` to reference stock `pak0.pk3` assets without copying copyrighted files. Register compile-time collision hulls via `[world.collision_proxies]`:

```toml
[world]
allow_stock_models = true

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"
```

### Convex `col_*` Collision Convention

Any glTF **node** whose name begins with `col_` (case-insensitive) is compiled at build time into an invisible (`SURF_NODRAW`) convex brush per triangle primitive (`CONTENTS_SOLID`, or `CONTENTS_PLAYERCLIP` for `col_clip_*`, see below) and is never drawn by the client:

- Author every `col_*` mesh convex; split L-shapes, walls with doorways, and stairs into separate `col_*` nodes.
- Pieces over `64` welded vertices or `40` hull faces automatically fall back to their oriented AABB box.
- Add an optional surface keyword immediately after `col_` to set footsteps, bullet impacts, and climbing behavior:
  - `col_wood_*`, `col_metal_*`, `col_glass_*`, `col_grass_*`, `col_gravel_*`, `col_snow_*`, `col_roof_*`, `col_rubble_*`, `col_ladder_*` (climbable), `col_slick_*`.
- **Solid vs movement-only clip.** A plain `col_*` hull is `CONTENTS_SOLID`: it stops players and vehicles **and** bullets, explosions, impact marks and the server's anti-wallhack line of sight (enemies behind it are not sent to clients). It must therefore hug geometry players can actually see. Name a piece `col_clip_*` (`col_clip_wood_*`, `col_clip_ladder_*`, … — the surface keyword follows `clip_`) to compile it as `CONTENTS_PLAYERCLIP` instead: it blocks infantry, vehicles and the bot navmesh, while shots, marks and sight pass through.
- For anything you can see through — railings, ladders, lattice masts, tank traps, X-braces, table and cart undersides — keep the coarse movement volume as one `col_clip_*` box and add thin solid `col_*` boxes on the visible members (rails, posts, stiles, beams, table tops, wheels). A single solid box around a see-through prop makes enemies vanish behind it and puts bullet holes in midair. The prop validator (`.agents/skills/etgold-prop-pipeline/scripts/validate_prop.py`) measures how much of each solid hull is air and fails above 35%.
- Brushes textured entirely with `common/clip` / `common/playerclip` compile the same way (`CONTENTS_PLAYERCLIP`, movement only); use a visible or `common/caulk` brush where shots must be stopped.

### Intentionally non-solid props

The modkit warns when a prop spans at least 64 units along any axis before scaling and has
no `col_*` hulls. For passable decorations such as curtains or low shrubs, list the exact
packaged model paths under `[world]` in `pack.toml`.

```toml
[world]
map = "my_first_map"
allow_missing_collision = ["models/props/curtain.glb", "models/foliage/shrub.glb"]
```

Paths match case-insensitively across hand-placed and scattered instances. This setting
suppresses only the missing-hull warning. Existing hulls still compile normally.

### Placing Props, LODs & Occluders

Place props either in TrenchBroom (`misc_gltf_prop` entity) or declaratively in `pack.toml` (`[[world.instances]]`):

- `lod1_model` + `lod1_dist` (default `2048` in `.map`, `4096` in `pack.toml`) switches to a simpler mesh at distance.
- `gameplay_occluder = 1` / `true` guarantees a cover prop is never culled on lower graphics tiers, preserving fair sightlines across all clients.

---

## 6. Declarative Foliage & Prop Scatter (`[[world.scatter]]`)

Populate forests, bushes, and boulder fields deterministically without hand-placing thousands of props:

```toml
[[world.scatter]]
name = "valley_pines"
seed = 2026
density_mask = "terrain/forest_mask.png"   # optional grayscale PNG (white = 100%, black = 0%)
splat_channel = 1                          # optional RGBA splat channel (0=R, 1=G, 2=B, 3=A)
exclusion_mask = "terrain/road_mask.png"   # optional grayscale mask (>= 50% blocks placement)
min_spacing = 192.0                        # strict minimum horizontal distance (Quake units)
density = 0.85                             # multiplier in (0.0, 1.0]
max_count = 1500                           # optional cap (uniformly distributed via reservoir sampling)
min_slope_deg = 0.0
max_slope_deg = 30.0
min_z = 32.0
max_z = 1200.0
scale_range = [0.85, 1.25]
z_offset = -8.0                            # sink trunks slightly to avoid floating bases on slopes
clearance = 128.0                          # auto-clearance around brushes, props, spawns & vehicles

[[world.scatter.props]]
model = "models/foliage/pine_a.glb"
weight = 2.5
lod1_model = "models/foliage/pine_a_lod1.glb"
lod1_dist = 3072.0
gameplay_occluder = true

[[world.scatter.props]]
model = "models/foliage/pine_b.glb"
weight = 1.0
```

Scattered props are 100% deterministic for a given `seed`, respect `MAX_EGW_INSTANCES`, automatically clear worldspawn brushes, manually placed props, `info_player_*` / `team_CTF_*` spawns, and `vehicle_spawn` pads, and compile `col_*` collision hulls identically to hand-placed props.

### GPU Ground Grass (`[[world.grass]]`)

Scatter is for props you can see individually (trees, rocks, ferns as `.glb`). Dense ground cover (hundreds of thousands of grass tufts) uses `[[world.grass]]` instead: the client grows alpha-card clumps on the GPU in streamed chunks around the camera, with wind sway and distance fade, and never creates per-tuft entities. Everything about where and how grass grows is map data; the client has no built-in grass of its own and draws nothing unless the map declares layers.

```toml
[world]
grass_mask = "maps/my_map/grass_mask.tga"   # optional, world-aligned RGBA (see below)
allow_stock_paths = ["models/foliage/"]     # needed to reference stock pak0 grass textures

[[world.grass]]
name = "meadow"
texture = "models/foliage/grassfoliage1"    # image file or Q3 shader name (stock or packaged)
material_weights = { "terrain/grass" = 1.0, "terrain/dirt" = 0.25 }
density = 6.0                               # clumps per 128x128-unit cell at full weight (0..64)
min_z = 32.0                                # elevation band (Z-up Quake units)
max_z = 1200.0
min_normal_z = 0.8                          # cos(max slope): 0.8 ~ 37 deg
height_range = [16.0, 28.0]                 # clump height / width ranges (units)
width_range = [24.0, 42.0]
patch_scale = 1200.0                        # noise patch size; patch_threshold -1 = everywhere
patch_threshold = -0.25
edge_bias = 0.6                             # extra growth along verges
moisture_bias = 0.4                         # > 0 favours wet (mask B) areas, < 0 dry ones
max_distance = 3600.0                       # draw distance (scaled down on lower hardware tiers)
tint_base = [0.38, 0.43, 0.28]              # colour multiplier at the root / tip
tint_tip = [0.58, 0.64, 0.38]
wind_strength = 1.0
seed = 1
# Look (all optional):
cards = 3                                   # crossed cards per clump: 1 single, 2 X, 3 star, 4 dense
alpha_cutoff = 0.32                         # alpha-test threshold for the texture (0.15..0.95)
roughness = 0.9
base_shade = 0.62                           # root darkening, 1.0 = none
fade_start = 0.62                           # fraction of max_distance where clumps start sinking
```

- **`material_weights`** chooses terrain materials **by name** (the names in `material_layers` / `[[world.materials]]`), so it does not matter which splat channel holds which material. Unlisted materials get weight `0`; leave it out entirely to grow on every terrain material. `etgold-modkit validate` rejects names that are not terrain materials of the world. The terrain blends at most the first 4 `material_layers` of a tile (one RGBA splat), and grass sees exactly what the terrain shows.
- **`grass_mask`** (optional) is one image covering the whole world's XY bounds: `R` = growth (black stops grass, e.g. roads and pads), `G` = verge strength used by `edge_bias`, `B` = moisture used by `moisture_bias`. Without a mask, grass grows wherever the terrain materials allow, and each layer treats the blend between materials it grows on and materials it does not as its verge.
- **Textures** must exist in your pack or be permitted via `allow_stock_paths`; a layer whose texture cannot be found is reported by `validate` and skipped in-game (there is no stand-in texture).
- Up to 32 layers per world. Layers are deterministic for a given `seed`.

---

## 7. Gameplay Entities, Lighting, Audio & Weather

All entities below are defined in `tools/trenchbroom/ETGold/ETGold.fgd` and preserved in `EgwManifest.entity_string`:

### `worldspawn` Keys

| Key | Example | Purpose |
| --- | --- | --- |
| `message` | `"Alpine Pass"` | Map display title (fallback when `[world] title` is unset) |
| `sky` | `"textures/skies/sd_batterysky"` | Q3 skybox shader |
| `atmosphere` | `"T=RAIN,B=5 10,C=0.5"` | W:ET rain/snow weather particle configuration |
| `fog` | `"textures/fog/valley_fog"` | Global fog override |
| `egw_no_fog` | `"1"` | Disable automatic EGW horizon haze (unless server sets `sv_fogDist`) |
| `sun_direction` | `"-0.45 -0.35 -0.82"` | Z-up directional sunlight vector (overridden by `[world.sun]`) |
| `sun_color` | `"255 245 224"` | Sunlight RGB (`0..1` or `0..255`) |
| `sun_intensity` | `"3.0"` | Sunlight intensity multiplier |
| `ambient_color` | `"61 71 87"` | Ambient fill RGB |
| `egw_command_map` | `"auto"` or `"levelshots/map_cc.tga"` | Overhead command map |
| `egw_bounds_mode` | `"clip_wall"`, `"out_of_bounds"`, `"both"` | Playable-area boundary enforcement mode (written automatically by `[world.bounds]`) |
| `egw_bounds_mins` | `"-15872 -15872"` | Playable XY minimum corner `[min_x, min_y]` |
| `egw_bounds_maxs` | `"15872 15872"` | Playable XY maximum corner `[max_x, max_y]` |
| `egw_bounds_return_secs` | `"10"` | Return-to-battlefield grace period in seconds |
| `egw_defending_team` | `"axis"` / `"allies"` | Maps without territories: this team wins when the `timelimit` runs out (ET's `wm_set_defending_team` + `wm_setwinner`). Without it the timelimit ends the round in a draw. |
| `egw_win_objectives` | `"radar_dish;depot"` | Maps without territories: `egw_objective`, `egw_dropoff_zone`, or `egw_carryable` ids (`;`, `,` or space separated, up to 64). Once all are complete (a `destructible` destroyed, a `constructible` built, a dropoff zone at `count_target`, or a carryable secured) the attackers win and the round ends (`wm_endround`). The attackers are the enemies of `egw_defending_team`, else the team that completed the objectives. |

### Core Gameplay Entities

- **Player spawns:** `team_CTF_redspawn` (Axis), `team_CTF_bluespawn` (Allies), `info_player_deathmatch`, `info_player_intermission` (the first one, with `angles` or `angle`, is where the Native host parks every player during the end-of-round intermission).
- **Vehicles:** `vehicle_spawn` (`vehicle_type` = `"tank"`, `"transport_truck"`, or any custom `<name>` defined under `vehicles/<name>.vehicle.toml`; or `vehicle_role` = `"tank"` / `"transport_truck"` to spawn each team's own vehicle, see [Team Vehicles](#team-vehicles-vehicle_role); `team` = `"axis"` / `"allies"` / `"neutral"`). Set `include_vehicles = true` under `[world]` in `pack.toml` to bundle ETGold's built-in vehicle `.glb` models and canonical `.vehicle.toml` definitions.
- **Territory / Frontline / Conquest:**
  - `territory_region` (brush volume with `region_id`, `region_name`, optional `is_hq_team`)
  - `territory_link` (`from_region`, `to_region` undirected lattice edge)
  - `territory_capture_point` (brush volume or origin linked to `region_id` + `point_name`)
  - `team_hq` (`team` = `"axis"` / `"allies"`, `region_id`)
- **Lighting, Audio & Map Markers:** `light` (`light`, `_color`, `radius`, `style`), `target_speaker` (`noise`, `spawnflags` for looped-on/global/activator/no-PVS, `wait`, `random`, `volume`, `radius`; scripted ambient maps can also ship `sound/maps/<map>.sps`), `target_location` (`message` for team chat / fireteam location callouts), `misc_commandmap_marker` (`message` / `track` / `shortname`, `team`, `customimage` / `customaxisimage` / `customalliesimage`, `spawnflags`).
- **Inline Brush Movers, Triggers & Logic:**
  - `func_door` (`speed`, `wait`, `lip`, `dmg`, `allowteams`, `team`, `key`, `locked`, `angle`/`angles`, `spawnflags`) and `func_door_rotating` (`distance`, `speed`, `wait`, `dmg`, `allowteams`, `team`, `key`, `locked`, `spawnflags`; include a `common/origin` brush for the hinge pivot).
  - `func_explosive` (`health`, `dmg`, `radius`, `mass`, `spawnflags`, `target`, `targetname`) and `func_static` (`spawnflags` bit `1` = start invisible / trigger-toggleable).
  - `trigger_multiple` (`wait`, `random`, `spawnflags`), `trigger_once` (`spawnflags`), `trigger_push` (`target` -> `target_position` for ballistic jump pads, or `angle`/`angles` + `speed`), `trigger_hurt` (`dmg`, `sound`, `spawnflags`).
    Add `"effect" "fire"` to a rectangular `trigger_hurt` for flames and rising smoke
    while the trigger is active. Use one ground-level box per pool, up to 2048 units
    per horizontal axis. Flames cover the bounding rectangle. Use `"spawnflags" "17"`
    to start off and deal damage at one-second intervals once triggered. Fire suppresses
    the default barbed-wire sound. An explicit custom hurt sound still works.
  - `target_relay` (`spawnflags` for team filter / random target), `target_delay` (`wait`/`delay`, `random`), `target_position` (jump-pad / camera aim target).
- **Compiler Volumes & Stock Props:** `func_terrain_cutout` (punches `ECM1` terrain holes), `func_portal_area` (`area_id`, `connected_areas`), `func_interior_probe` (focuses `EPV1` probe baking), `misc_bsp_prefab` (`bsp_path`, `portal_area`), and `misc_gamemodel` (`.md3`/`.mdc` static/scripted prop with `model`, `skin`, `modelscale`).

---

## 8. Playable-Area Boundaries (`[world.bounds]`)

Open-terrain `.egw` worlds do not require manually drawing skybox-high clip brushes around the map in TrenchBroom. Add `[world.bounds]` to `pack.toml` to keep both on-foot players (`bg_pmove`) and drivable vehicles (`bg_vmove`) inside the playable footprint with identical client/server `CollisionWorld` parity:

```toml
[world.bounds]
mode = "clip_wall"           # "clip_wall" (default), "out_of_bounds", or "both"
inset = 256.0                # inward margin (Quake units) from terrain / explicit XY edges
return_timeout_secs = 10.0   # grace period before kill/eject in "out_of_bounds" or "both"
# mins_xy = [-16384.0, -16384.0]  # optional override (defaults to combined terrain XY)
# maxs_xy = [16384.0, 16384.0]
# wall_height_min = -2048.0       # optional vertical clip-wall overrides
# wall_height_max = 8192.0
```

### Enforcement Modes

- **`clip_wall` (default):** Synthesizes four invisible (`SURF_NODRAW | SURF_NOIMPACT | SURF_NOMARKS`), corner-sealed `CONTENTS_SOLID | CONTENTS_PLAYERCLIP` axial brushes enclosing the inset playable XY rectangle across the full vertical airspace. Because the brushes are baked directly into `EgwManifest.collision_brushes`, both client prediction (`bg_pmove` / `vmove`) and server authoritative physics stop infantry and vehicles at the exact same plane with zero desync.
- **`out_of_bounds`:** Writes `egw_bounds_*` metadata keys into `worldspawn` so `etgold-server` displays a return-to-battlefield countdown banner (`cp`) when an alive player or vehicle crosses the inset playable box, resets immediately upon re-entry, and kills players / ejects & destroys vehicles if the timer expires (spectators, dead players, and intermission are exempt). Whenever `inset > 0` (or terrain extends past `mins_xy..maxs_xy`), `etgold-modkit` also emits four outer safety clip walls at the raw terrain edge so no one can drive into the void during their countdown.
- **`both`:** Combines the soft out-of-bounds return timer at the inset playable rectangle with hard perimeter clip walls at the outer terrain / boundary edge.

### Aligning Playable Bounds with Terrain Edges & `[world.skybox_3d]` Vistas

When pairing an open valley heightfield with a surrounding 3D mountain skybox (`[world.skybox_3d]`, #147):

1. Set `inset` to at least `256`–`512` Quake units (`~8`–`16 m`) inside the heightfield perimeter so players and tanks never look straight down over the raw terrain mesh edge.
2. Sculpt a gentle natural perimeter ridge or treeline strip inside that outer inset margin so the transition into the surrounding `[world.skybox_3d]` vista looks continuous from ground level.
3. For soft-border battlefield maps (e.g. wide tank valleys), use `mode = "both"` (or `mode = "out_of_bounds"`) with `inset = 512.0` and `return_timeout_secs = 10.0`: players get a clear warning before hitting the terrain edge, and the outer safety clip walls guarantee nobody can ever escape off the heightfield.

---

## 9. Custom Data-Driven Vehicles (`vehicles/<name>.vehicle.toml`)

Maps can add entirely new drivable vehicle types (jeeps, halftracks, armoured cars, motorbikes, self-propelled guns, etc.) purely through PK3 data — no engine or client changes required. Built-in `tank` (ID `0`) and `transport_truck` (ID `1`) use the exact same schema.

### Discovery & `pack.toml` Registration

Place vehicle definitions at `vehicles/<name>.vehicle.toml` (or `src/vehicles/<name>.vehicle.toml`) in your pack directory. `etgold-modkit` discovers them automatically and packages every validated definition at `vehicles/<name>.vehicle.toml` inside the `.pk3`. You may also list them explicitly in `pack.toml`:

```toml
[world]
map = "my_valley"
include_vehicles = true          # optional: also bundle built-in tank & transport_truck assets

[[world.vehicles]]
definition = "vehicles/willys_jeep.vehicle.toml"
```

The filename stem **must** match the `name` field inside the TOML file (e.g., `vehicles/willys_jeep.vehicle.toml` declares `name = "willys_jeep"`). Place the vehicle in TrenchBroom using a standard `vehicle_spawn` entity with `vehicle_type "willys_jeep"`. If a map references an unknown `vehicle_type`, the engine logs a warning and skips that spawn cleanly.

### Example `vehicles/willys_jeep.vehicle.toml`

All coordinates use native id Tech 3 **right-handed `+Z`-up** Quake units (`+X` forward, `+Y` left, `+Z` up, `z = 0` at the wheel/track ground contact plane):

```toml
schema_version = 1
name = "willys_jeep"
display_name = "Willys MB Jeep"
class = "wheeled"                # "tracked" (neutral-steer) | "wheeled" (Ackermann steer)

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
# Optional local sub-boxes validated against the hull envelope:
collision_boxes = [
    { mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0] },
]

[handling]
max_forward_speed = 540.0
max_reverse_speed = 180.0
acceleration = 380.0
brake_decel = 520.0
rolling_drag = 1.1
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 38.0
wheel_radius = 14.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [[48.0, 28.0], [48.0, -28.0], [-48.0, 28.0], [-48.0, -28.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180                 # 1..=1023 (10-bit wire health budget)
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.5
explosive = 1.25
anti_tank = 2.0

[[seats]]
label = "Driver"
role = "driver"                  # "driver" | "driver_gunner" | "gunner" | "passenger"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
can_fire_personal_weapon = false
pitch_min_deg = -45.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 58.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
weapon_slot = "top_mg"           # references [weapons.top_mg] (or "main_cannon")
pitch_min_deg = -50.0
pitch_max_deg = 20.0
yaw_min_deg = -120.0             # optional relative yaw traverse limits (omit for 360°)
yaw_max_deg = 120.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"          # optional reference to existing W:ET weapon/ordnance profile
pivot_offset = [-24.0, 0.0, 52.0]
muzzle_tag = "tag_muzzle_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/willys_jeep_lod0.glb"   # .glb or .md3
model_lod1 = "models/vehicles/willys_jeep_lod1.glb"   # optional distant/Low-tier LOD1
damaged_model = "models/vehicles/willys_jeep_wreck.glb"
hull_node = "hull"
top_mg_node = "rear_mg"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]

[audio]
engine_profile = "truck"         # "tank" | "truck" | "generic"
idle_loop = "sound/vehicles/truck/truck_idle.wav"
move_loop = "sound/vehicles/truck/truck_move.wav"
has_gears = true

[effects]
exhaust = "effects/vehicles/jeep_exhaust.etgfx"
damaged_smoke = "effects/vehicles/jeep_smoke.etgfx"
destruction = "effects/vehicles/jeep_boom.etgfx"
```

### Vehicle Budgets & Validation

`etgold-modkit validate` and runtime `VehicleDefinition::parse_toml` enforce strict untrusted-input bounds:

| Property | Limit | Notes |
| --- | ---: | --- |
| Definition file size | `64 KiB` | `MAX_VEHICLE_DEF_BYTES` |
| Custom vehicles per world pack | `64` | `MAX_WORLD_VEHICLES` (total registry cap `255` including built-ins) |
| Seats per vehicle | `1..=8` | `MAX_VEHICLE_SEATS`; seat `0` must be `"driver"` or `"driver_gunner"` |
| Suspension probes | `3..=8` | Must sit within `±64` units of hull XY bounds |
| Hull extents (X, Y, Z) | `16..=1024` | Quake units per axis; optional `collision_boxes` capped at `16` |
| Hull hit points | `1..=1023` | Matches 10-bit wire `EntityState::density` |
| Models / audio / effects | Packaged or stock | `.glb` assets are parsed at build time; stock `.md3`/`sound/` require `allow_stock_models = true` or `allow_stock_paths` |

### `sv_pure` & Client/Server Physics Parity

In `EtGoldNative` matches, the server advertises each registered vehicle definition across reserved configstrings `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END` (`48..64`) as `id -> (name, vfs_path, content_hash)` alongside the `sv_pure` PK3 checksum set. Clients verify the local `.vehicle.toml` content hash matches before running `bg_vmove` prediction so handling, suspension, and hull collision remain bit-identical with server authority. Snapshots carry the stable definition ID in `EntityState::modelindex` (`1 = tank`, `2 = transport_truck`, `3+ = custom`).

---

### Team Vehicles (`vehicle_role`)

Allied and Axis crews can drive their own vehicles. ETGold ships four stock team definitions built
from stock W:ET models (`pak0.pk3`, referenced by path). They use the built-in tank and truck armour,
weapons and seats:

| Definition | Team | Role | Model |
|---|---|---|---|
| `allied_tank` | allies | `tank` | Churchill (`stock_rig = "churchill"`) |
| `axis_tank` | axis | `tank` | Jagdpanther (`jagdpanther_africa_body.md3` + `_turret.md3`), larger hull |
| `allied_truck` | allies | `transport_truck` | Flatbed Opel Blitz (`blitzbody2.md3`) |
| `axis_truck` | axis | `transport_truck` | Opel Blitz with bed sides (`blitzbody.md3`) |

The server registers them after the map's own definitions and publishes only the ones a pad uses.
Clients read them from the engine, so no `.pk3` needs to carry them. A map file with the same name
(e.g. `vehicles/axis_tank.vehicle.toml`) replaces the stock definition.

A pad chooses its definition per owning team. Keys are listed from highest to lowest precedence:

| Key | Effect |
|---|---|
| `vehicle_type_axis` / `vehicle_type_allies` | Explicit definition for that team only. |
| `vehicle_type` | Explicit definition for every team. Classic pads such as `vehicle_type "tank"` keep the built-in tank for both sides. |
| `vehicle_role` | The owning team's definition for that role (`"truck"` aliases `"transport_truck"`). A neutral pad, or a role without a team definition, falls back to the definition named like the role. |

`team "owner"` pads switch to the new owner's definition when they respawn after a change of hands.

Definitions declare the role and team with three optional top-level keys:

```toml
archetype = "tank"   # inherit the built-in tank/truck rules (sprung body, damage, shell, fallback rig)
role = "tank"        # vehicle_role this definition answers
team = "axis"        # "axis" | "allies"; omit for a team-neutral role vehicle
```

A map can declare its own role vehicles (e.g. a `tiger` with `role = "tank"`, `team = "axis"`). Map
definitions are matched before the stock ones. `[render] stock_rig = "churchill" | "opel_blitz"`
renders the articulated stock Churchill or Opel Blitz rig. The rig takes its team hull and wreck
`.md3` from `stock_hull_*` / `damaged_model` / `stock_damaged_axis`. A custom `.md3` hull with a
turret and a `[weapons.top_mg]` gets the stock MG42 (Axis) or Browning (Allies) nest at the
`top_mg` `pivot_offset`.

### Extended `.vehicle.toml` Capabilities (Watercraft, Custom Weapons, Audio Overrides)

- **Vehicle classes (`class`):** `"tracked"`, `"wheeled"`, `"watercraft"` (floats and propels in `.egw` water volumes; immobilized on dry land), or `"amphibious"` (drives on land and floats/propels in water). Watercraft and amphibious vehicles survive water immersion (only lava/slime destroys them).
- **Buoyancy (`[buoyancy]`):** optional `draft`, `water_max_speed`, `water_accel`, `water_turn_rate`, `water_drag`, and `buoyancy_stiffness` (sane defaults apply when omitted on watercraft/amphibious vehicles).
- **Data-driven weapons (`[weapons.main_cannon]`, `[weapons.top_mg]`, `[[weapons.custom]]`):** support `fire_mode = "hitscan" | "projectile"`, `damage`, `fire_interval_ms` / `rpm`, `projectile_speed`, `gravity_scale`, `splash_radius`, `splash_damage`, `burst_count`, `burst_interval_ms`, `clip_size`, `reload_ms`, `spread_deg`, and `fire_sound`, plus seat `weapon_slot` bindings (`"main_cannon"`, `"top_mg"`, or a custom weapon `name`) with per-seat yaw/pitch limits and muzzle offsets.
- **Custom audio overrides (`[audio]`):** optional VFS sound paths (`idle_loop`, `move_loop`, `rev_up` / `revup`, `rev_down` / `revdown`, `turret_spin` / `turret_loop`, `horn`, `weapon_fire`, `main_weapon_fire`, `mg_fire`, `mg_overheat`, `destruction`, `suspension_thump`), all validated by `etgold-modkit validate` and falling back cleanly to built-in defaults when omitted.

## 9b. Territory-Owned Vehicle Pads & Small-Population Layout

These keys are general: any `.egw` map with `territory_region` volumes can use them. Iron Valley
is the reference map.

### `vehicle_spawn` gating keys

| Key | Value | Effect |
|---|---|---|
| `team` | `"owner"` (plus `axis` / `allies` / `neutral` as before) | The pad belongs to whoever owns `region_id`. A neutral region spawns nothing. When the region changes hands, an **unoccupied** vehicle from the pad is removed at once and the pad respawns for the new owner after `respawn_time`. A vehicle that was crewed at the moment of the flip stays with its crew. Once it is left empty for 30 s it is removed so the pad can respawn. |
| `region_id` | territory region id | Required with `team "owner"`. With any team, a region disabled by the small-population layout (below) disables the pad for the round. |
| `objective_id` | `egw_objective` id | The pad only (re)spawns while that objective is operational (built/intact; unknown ids count as operational). Typically a `vehicle_depot` objective. Vehicles already on the field are not removed when the objective goes down. |
| `respawn_time` | seconds | Unchanged: respawn delay after destruction. It also sets the delay before a pad respawns after an ownership change. |

Gated pads start empty and spawn on the first server frame their conditions allow. Ownership comes
from the territory configstrings. On maps whose gametype runs no territory engine, `team "owner"`
pads fall back to a neutral vehicle after 3 s. A pad with `team "owner"` and no `region_id`
never spawns (a warning is logged). Missing or invalid values log a warning and fall back to the
classic behaviour.

```text
{
"classname" "vehicle_spawn"
"vehicle_type" "light_car"
"team" "owner"
"region_id" "millford"
"objective_id" "millford_motor_pool"
"respawn_time" "20"
"origin" "1024 -512 96"
"angle" "90"
}
```

### Small-population layout (`min_players`)

`min_players "<N>"` is accepted on `territory_region`, `territory_link` and
`territory_capture_point`. It is evaluated **once per round, when the match starts** (when the
first player joins a team). It counts every connected client, humans and bots, including players
still loading after a map change. The lattice never changes mid-round. If the count is below `N`:

- **`territory_region`:** the region is *inactive*. It stays neutral, cannot be captured, is
  dropped from the lattice (all its links go too) and its spawns are unusable. Bots never target
  it, and it does not count towards dominance or time-limit region totals. HQ regions ignore
  `min_players` (a warning is logged).
- **`territory_link`:** the link is removed. When several link entities describe the same edge,
  the highest `min_players` wins.
- **`territory_capture_point`:** the point is removed from its region. A non-HQ region left with
  no capture points becomes inactive.

Clients see inactive regions without links or capture points. The region record in
`CS_TERRITORY_REGIONS_BASE` also carries an optional 16th field, `ext_flags`, where bit 0
(`REGION_EXT_FLAG_INACTIVE`) marks the region as inactive. Older decoders ignore the extra field.
The ETGold client draws inactive regions hatched and labelled "(inactive)" on the command map, and
leaves them out of links, deploy targets, spawn chips, the next-objective hint and the sector counts
on the HUD, scoreboard and debriefing.

For example, a 9-region map can set `min_players "20"` on two outer flank sectors and their links
so small servers fight over the 7-region core before opening the full lattice.

### Iron Valley `light_car`

`maps/ironvalley/vehicles/light_car.vehicle.toml` is a fast, lightly armoured, open-top field car
with four seats: driver, front passenger, a rear passenger who can fire their own weapon, and a
second rear passenger. Its top speed is 672 u/s (1.6× the truck), with quick acceleration and
220 HP. Damage multipliers are bullet ×0.2, explosive ×0.5 and anti-tank ×1.0, so one Panzerfaust
or 2–3 grenades destroy it. `etgold-modkit build maps/ironvalley` packages the TOML (it prefers
the map directory copy over the embedded one) and the Blender-authored model as
`models/vehicles/light_car_lod0.glb` / `light_car_lod1.glb`, read from
`maps/ironvalley/vehicles/light_car/light_car.glb` / `light_car_lod1.glb`.

The model follows the prop pipeline (`.agents/skills/etgold-prop-pipeline`): `reference.png`
concept art, `build.py` (run with `blender --background --python
maps/ironvalley/vehicles/light_car/build.py -- --preview-manifest <textures.json>`), and
`make_textures.py` for its three original textures (camouflage paint, seat leatherette, olive kit
paint). Other materials reference stock W:ET textures by VFS path. Vehicle `.glb` rules: one
`hull` node; each `wheel_*` node carries only its wheel, with every primitive's bounding box
centred on the hub (the client's spin and steer pivot); `tag_seat_*` empties mirror the seats'
`local_offset`s. Materials named with a stock texture path (`textures/...`, `models/...`) or
carrying embedded textures render with that texture times a linear `baseColorFactor` tint, and
are scorched at load time on wrecks.

---

## 9c. Mountable MG42 Emplacements (`misc_mg42`)

`.egw` maps get the stock ET fixed MG42. The Native game host spawns every `misc_mg42` point
entity with the same rules as ET:Legacy `g_misc.c`. There is nothing to package: the gun
(`models/multiplayer/mg42/mg42.md3`) and the tripod (`models/mapobjects/weapons/mg42b.md3`) are
pak0 models that the server registers in `CS_MODELS`.

```
{
"classname" "misc_mg42"
"origin" "1024 -512 88"   // 24 units above the floor the gunner stands on
"angle" "90"              // centre of the fire arc (or "angles" "pitch yaw roll")
"harc" "57.5"             // optional: half horizontal arc, degrees left and right
"varc" "45"               // optional: degrees up from the centre (half of it down)
"health" "350"            // optional
"team" "axis"             // optional: only this team can mount / repair it
"spawnflags" "0"          // optional: 1 = HIGH muzzle (+16), 2 = no tripod
}
```

| Key | Default | Notes |
|---|---|---|
| `origin` | required | Like the ET editor box `(-16 -16 -24) (16 16 24)`: put the origin 24 units above the floor. The gun sits 24 units above the origin and the solid tripod 24 units below it. A player can mount only when the gun is 0–40 units above the player origin, so a floating or buried origin makes the gun unusable. |
| `angle` / `angles` | `0` | The arc centre. Players mount from behind or beside the gun, never in front of the muzzle. |
| `harc` | `57.5` | `0` or no key gives the default. Explicit values are clamped to `45..180`. |
| `varc` | `45` | The view can rise `varc` degrees above the centre pitch and drop `varc / 2` below it. |
| `health` | `350` | `MG42_MULTIPLAYER_HEALTH`. Bad values log a warning and use the default. |
| `team` | anyone | `axis` / `allies`. A team-locked gun ignores damage from its own team. A neutral gun takes damage from everyone, as in ET. |
| `spawnflags` | `0` | `1` (`HIGH`) raises the muzzle 16 units so it fires over a parapet. `2` (`NOTRIPOD`) leaves out the solid tripod: bullets cannot hit the gun and only explosions damage it. |

In game:

- **Mount / dismount:** look at the gun from within 96 units and press `+activate` (the hand
  shows the MG42 hint). You cannot mount while crouched or prone, while cooking a grenade, or
  with a scoped or set weapon. The gunner stays 36 units behind the gun. Movement is locked, and
  the view turns at most 300°/s inside `harc` / `varc`. This clamp runs in the shared
  `bg_pmove` port, so client prediction matches the server.
- **Firing:** `WP_DUMMY_MG42`: one round every 66 ms, 20 damage (50 on a head shot), spread 100
  with no range fall-off. Rounds are lag-compensated like infantry bullets.
- **Overheat:** heat builds per shot up to 1500, then the gun locks out for 2 s
  (`EV_WEAP_OVERHEAT`). The gun keeps its heat and lockout when the gunner leaves, and an unmanned
  gun cools at 330/s.
- **Damage and repair:** bullets hit the tripod and explosions hit the gun and tripod. At 0
  health the gun is wrecked: it smokes, shows frame 2, can't be mounted and throws off its gunner.
  An engineer aiming the pliers at it from within 64 units sees the `HINT_BUILD` bar fill. Each
  hit adds 3 of 255 and costs 150 ms of the engineer charge bar. When the bar fills, the gun is
  back at full health (`EV_MG42_FIXED`, "You have repaired the MG 42").
- **Other players** see the gunner behind the gun, and the barrel follows the gunner's view.

Budget: up to 48 emplacements per map. They use entity slots `416..512`, two per gun. Extra
guns are skipped with a warning.

### Shared objective HUD

Use the same objective presentation on every large map. The compass points to
the highest-priority task and breaks ties by distance. The command map uses the
same label and position. Nearby badges fade with distance and around the sights.
The capture bar remains visible with the compass hidden. Players can disable
badges with `cg_drawObjectiveMarkers 0` or the whole HUD with `cg_draw2D 0`.

| Gameplay | Shared presentation |
|---|---|
| Territory points | Eligible points show capture flags, threatened sectors show shields and disconnected sectors show supply warnings. Ownership and capture progress stay visible on the map. |
| Scenario holds | The capture bar shows server progress, remaining seconds and contest status. See [Native scenarios](scenarios.md). |
| `egw_capture_flag` | The server flips ownership on touch. The bar reports ownership inside the spherical `radius`. Flags that require a later stage or are permanently locked leave the active list. |
| `egw_objective`, `egw_carryable`, `egw_dropoff_zone` | Build and demolition markers follow team permissions and prerequisites. Only an item in transit activates its destination. The courier sees Deliver, teammates see Secure and opponents see Defend. |

The four native entity types above inherit defaults. TrenchBroom exposes these optional
keys through the shared `ObjectiveHUD` base class.

| Key | Default | Effect |
|---|---|---|
| `hud_label` | `objective_name` or `flag_name` | Short label of up to 24 characters for badges and maps. Announcements keep the full name. |
| `hud_priority` | `auto` | `primary` enables directional guidance. `secondary` keeps the marker out of primary selection. By default, friendly flags and construction sites are secondary. On territory maps, set an explicit priority to add a side task alongside sectors. |
| `hud_marker` | `1` | Set to `0` to hide just the projected badge. Map guidance and local capture feedback remain available. |

An armed objective temporarily overrides its regular priority and marker hint.
The native server publishes its location and deadline in the objective
configstring so defenders outside the local snapshot can see the alert.
The earliest deadline wins when several charges affect the same site.

The native server publishes these hints in existing objective configstrings.
There are 18 slots. Budget one per construction or demolition site, carryable and
delivery zone, plus one per simultaneously capturable flag. When flags exceed
the remaining slots the server lists active flags first. Dublon uses the last
slot for successive forward flags. Older servers still provide the original
command-map data.

For a new pack, use the entities below to define tasks, prerequisites and named
targets. The HUD reads their labels and progress automatically. To add
timed holds, a moving escort, changing spawn groups, a relay race or team radio,
see [Native scenarios](scenarios.md). The [two-stage example](examples/hold.toml)
works without any moving geometry.

Check both teams, stage changes, contests, hidden compass, scoped view and reset
during a live playtest.

### Forward flag handover

When ownership changes, the server plays a sound at the flag and pauses further
captures for one second. For a moving banner, place a solid `misc_gltf_prop`
mast at the `egw_capture_flag` origin. Give `model_axis`, `model_allies` and
`model_neutral` the cloth alone, each in its raised position relative to the
base of the mast. Set `hoist_drop` to the distance in map units (1–256) that
keeps the lowered cloth above the base. Dublon uses 76. The old banner drops
for half a second and the new one rises for half a second.

Leave `hoist_drop` at zero for complete pole models. The server supplies a
solid pole when a model is active. The stock checkpoint uses its own animation.

## 9d. Map Objectives & Supply Cabinets (`egw_objective`, `misc_cabinet_*`)

`.egw` maps declare constructible and destructible objectives as point entities. The Native game
host runs them. There are no scripts: each objective carries its rules, models and collision in
its own keys.

```
{
"classname" "egw_objective"
"objective_id" "radar_dish"            // unique, required (no spaces or ':')
"objective_name" "Radar Hill dish"     // used in announcements
"origin" "8192 -4096 512"
"angle" "90"                           // yaw of the models and solid boxes
"kind" "destructible"                  // or "constructible" (starts unbuilt)
"team" "owner"                         // "axis" | "allies" | "owner" (owner of region_id)
"region_id" "radar_hill"
"rebuildable" "1"
"satchel" "0"
"radius" "160"
"build_time_ms" "15000"
"model_built" "models/ironvalley/radar_dish_large.glb"
"model_unbuilt" ""
"model_destroyed" "models/ironvalley/radar_dish_large_destroyed.glb"
"solid_boxes" "-96 -96 0 96 96 256;-32 -32 256 32 32 384"
"effect" "radar_intel"
}
```

| Key | Default | Notes |
|---|---|---|
| `objective_id` | required | Unique. `vehicle_spawn` pads refer to it with their own `objective_id` key. |
| `objective_name` | the id | Display name. Quotes, `\`, `;` and `%` are stripped. |
| `kind` | `destructible` | `destructible` starts intact. `constructible` starts unbuilt. |
| `team` | `owner` | The team whose engineers build and repair the objective. The other team destroys it. `owner` follows the territory owner of `region_id`. In a neutral region nobody can build, and either team can destroy. |
| `rebuildable` | `1` | Destructible: engineers can rebuild it after it is destroyed. Constructible: once built, the enemy can destroy it (`0` makes it permanent). |
| `satchel` | `0` | `1`: covert ops satchels destroy it as well as dynamite. |
| `radius` | `160` | Interaction reach. It is measured to the origin or to the nearest solid box, so long structures (bridges) can be worked on along their whole length. Accepted range `16..4096`. |
| `build_time_ms` | `15000` | Build time for one engineer. Several engineers add their work together. Accepted range `250..600000`. |
| `chargebarreq` | `1.0` | Engineer charge bars consumed by a complete build (`0.0..10.0`; alias `constructible_chargebarreq`). |
| `model_built` / `model_unbuilt` / `model_destroyed` | empty | VFS paths to `.glb` / `.gltf` / `.md3` / `.mdc` models. An empty key draws nothing in that state. "Unbuilt" covers both never-built and destroyed constructibles. `col_*` nodes in a `.glb` are not drawn. Stock pak0 models can be referenced by path. |
| `solid_boxes` | none | `x0 y0 z0 x1 y1 z1;...` local-space boxes rotated by `angle`, up to 16 per objective. They block players, vehicles and bullets only while the objective is built or intact. The server and client prediction collide with the same oriented boxes. |
| `solid_boxes_unbuilt` / `solid_boxes_destroyed` | none | Same format. Collision of `model_unbuilt` (the construction site: marker crates, sandbags, plank stacks, which are solid in stock W:ET) and of `model_destroyed` (the wreck), active only in that state. Keep the origin outside them so engineers can reach it. The under-construction blueprint is never solid. |
| `effect` | `none` | See below. |
| `requires_objectives` | none | Comma-, semicolon-, or space-separated `objective_id`s (up to 16) that must be complete (a `destructible` destroyed, a `constructible` built, a dropoff zone completed, or a carryable captured) before this objective unlocks. Also accepted on `team_CTF_redspawn`, `team_CTF_bluespawn`, `info_player_deathmatch` (deepest unlocked stage spawns are preferred), `vehicle_spawn`, `egw_carryable`, and `egw_dropoff_zone`. |
| `on_built_target` / `on_destroyed_target` | none | Comma-, semicolon-, or space-separated world-entity `targetname`s (up to 16) fired through the trigger graph (`func_door`, `func_door_rotating`, `func_explosive`, `func_static`, `target_speaker`, `trigger_hurt`, `target_relay`, `target_delay`, `misc_commandmap_marker`) when built or destroyed. |
| `announce_built` / `announce_destroyed` / `announce_construction_started` | stock text | Optional custom announcement text for state transitions (omitted keys keep the default announcements). |
| `vo_built_axis` / `vo_built_allies` / `vo_destroyed_axis` / `vo_destroyed_allies` | stock HQ lines | Optional per-team sound script name (e.g. `allies_hq_objective_destroyed`) or packaged VFS `.wav` path played via `EV_GLOBAL_TEAM_SOUND` (`"none"` or `"silent"` suppresses that team's default line). |

**Playing them.** An engineer holding the pliers inside `radius` sees the build cursor hint
with a progress bar and builds by holding `+attack`. Partial work stays in place. The blueprint
(the built model with the construction shader) shows how far construction has got. A
construction cannot finish while a player stands inside its solid boxes, and the builder is told
to clear the area. To destroy an objective, an enemy engineer arms dynamite within `radius`. You
cannot arm dynamite near a standing objective of your own team. Planting and defusing are
announced to both teams, and the explosion destroys the objective. Holding dynamite (or a
satchel, where `satchel "1"`) near a target shows the dynamite hint. Both teams hear about every
state change (centerprint and console). Bridges also get a banner print.

**Effects**

- `radar_intel` scans every two seconds for the owner of the intact dish's active region.
  Enemy players must be in an active region adjacent to one the team owns and visible
  from four units above the highest built collision box. The command map receives
  Native `entnfo` radar entries (map entity type `64`) at 128-unit precision.
  Teammate sightings and manual spots take priority and work even when the dish is down.
  Players who are visible in the snapshot are drawn at their exact position.
- `command_post`: the `info_player_deathmatch` forward spawns inside `region_id` can be used by
  the region owner only while this objective is built **for the current owner**. When the region
  changes hands, a command post built by the old owner is abandoned (reset to unbuilt and
  announced). Team spawns (`team_CTF_*spawn`) and regions without a command post keep their
  normal behaviour.
- `vehicle_depot`: `vehicle_spawn` pads with a matching `objective_id` only spawn or respawn
  vehicles while the depot stands (see 9b).
- `bridge`: no extra rule, because the solid boxes do the work. Announced loudly.

```
{
"classname" "misc_cabinet_health"    // or misc_cabinet_supply
"origin" "1024 2048 64"
"radius" "96"
"team" "owner"                       // axis | allies | owner | any (default any)
"region_id" "millford"               // needed for "owner"
}
```

The server networks each cabinet as the stock `ET_CABINET_H` / `ET_CABINET_A` stand (one entity
slot after the objectives), with supply packs that follow its pool. Living players of the allowed
team within `radius` gain `healrate` health per second (default 20, up to their maximum) or
`ammorate` magic-ammo clips per second (default 1). Optional `healtotal` / `ammototal` pools are
unlimited by default and regain one point every 10 s / 60 s. `angle` sets the stand yaw. If you
bake the stand model into the static world, set `"static_stand" "1"` at its exact origin and yaw so
only the packs are networked and the stand is not drawn twice. Like the territory supply rule, cabinets in a region cut off from
HQ do not work.

Budgets: up to 64 objectives, 128 cabinets, 32 carryables, and 32 dropoff zones per map. Each objective uses `2 + boxes` entity
slots in `128..416` (288 in total), and an objective that does not fit becomes logic-only, with a warning. Each
distinct model path takes one `CS_MODELS` slot. Bad or missing keys log a warning and fall back to
their defaults. An objective without a valid `objective_id` or `origin` is skipped.

### Objective Chaining & Carryables (`egw_carryable`, `egw_dropoff_zone`)

Multi-stage assault and heist maps (such as blowing a vault gate to unlock forward spawns and steal
two gold crates into a getaway truck) are authored declaratively without map scripts:

```text
{
"classname" "egw_objective"
"objective_id" "vault_gate"
"objective_name" "Bank Vault Gate"
"origin" "0 0 0"
"kind" "destructible"
"team" "axis"
"rebuildable" "0"
"on_destroyed_target" "vault_alarm, vault_door"
"announce_destroyed" "Allies have breached the Bank Vault!"
}
{
"classname" "team_CTF_bluespawn"
"origin" "-128 0 32"
"requires_objectives" "vault_gate"
}
{
"classname" "egw_carryable"
"objective_id" "gold_crate"
"carryable_id" "gold"
"objective_name" "Gold Crate"
"team" "allies"                      // team that picks up & carries; Axis defend and return on touch
"origin" "256 0 16"
"model" "models/props/gold_crate.glb"
"radius" "48"
"return_secs" "30"                   // auto-return after drop (0 = never; alias: return_time_ms)
"defender_return" "1"                // defenders touching a dropped crate return it immediately
"respawn_on_capture" "1"             // respawn at home until dropoff count_target is met
"requires_objectives" "vault_gate"
"on_pickup_target" "alarm_speaker"
"on_capture_target" "truck_crate_loaded"
}
{
"classname" "egw_dropoff_zone"
"objective_id" "gold_delivery"
"objective_name" "Getaway Truck"
"carryable_id" "gold"                // matches egw_carryable.carryable_id or objective_id
"team" "allies"
"count_target" "2"                   // alias: required_count (1..64)
"origin" "1024 0 16"
"radius" "96"                        // or use mins/maxs or an inline brush volume
"requires_objectives" "vault_gate"
"on_complete_target" "truck_gate"
"announce_complete" "All gold crates secured!"
}
```

- **Pickup, drop, and return:** Living players of `team` touching an unlocked `egw_carryable` carry
  it (`PW_REDFLAG` / `PW_BLUEFLAG` HUD icon, overhead carrier icon, and `ME_PLAYER_OBJECTIVE` on
  the command map). Dying, disconnecting, switching teams, entering limbo, or running `dropobj`
  drops the item on the ground as an `ET_ITEM`. Defenders touching a dropped item return it to home
  when `defender_return "1"`, and any dropped item auto-returns after `return_secs` / `return_time_ms`.
- **Delivery & chaining:** Carrying a matching item into an unlocked `egw_dropoff_zone` increments
  its counter and fires `on_capture_target` / `on_deliver_target`. Reaching `count_target` fires
  `on_complete_target`, completes the zone's `objective_id`, unlocks any downstream
  `requires_objectives` stages/spawns/vehicle pads, and satisfies `worldspawn.egw_win_objectives`.
- **Validation:** `etgold-modkit validate` verifies `egw_carryable` `model` assets, custom `vo_*`
  sound paths, and that every `requires_objectives` ID refers to an existing non-self objective.

### Destructible bridges and assault footbridges (Iron Valley example)

Iron Valley's generator (`crates/etgold-modkit/src/showcase/river.rs`) shows two bridge
patterns that any map can copy:

- **Destructible road span.** Keep the abutment ends and the pier as world brushes and make the
  middle span an `egw_objective` (`kind "destructible"`, `team "owner"`, `effect "bridge"`).
  Its `solid_boxes` repeat the deck slab and both parapets in local space (origin on the deck-top
  centre line, `+X` along the bridge, `angle` = the bridge yaw with decimals so the boxes meet
  the permanent stubs exactly). `model_built` / `model_destroyed` are `.glb` models of the intact
  span and of the wreck (drooping ends, slabs on the river bed). The generator builds them in
  code from the bridge size, using stock shader names as glTF material names. While the span is
  down, vehicles must find another way across and infantry can still swim.
- **Engineer assault footbridge.** On a two-sided beach exit, a `kind "constructible"`
  objective places a 600-unit timber span (`models/ironvalley/assault_footbridge.glb`, walking
  surface 72 units above its origin). Permanent stone jetties (world brushes) carry the path from
  each beach out to the ends of the span, so the objective only has to cover the deepest water.

---

## 9e. Field Boundaries and Cover Rooms (Iron Valley example)

Open meadows between objectives give 10 to 20 s of exposure and very long sightlines. Iron
Valley (`showcase/fieldcraft.rs`) breaks the valley floor into rooms of 1,500 to 3,000 units:

- A jittered, slightly rotated parcel lattice (about 1,850 units). Each parcel is either a wood,
  filled edge to edge with trees so it has a crisp straight edge and a bush skirt, or a field
  room. Shared field edges become `hedgerow` props (with `col_*` hulls that block movement and
  sight), waist-high dry-stone walls (40-unit world brushes that can be vaulted) or tree belts.
- Every barrier run is at most about 1,000 units long and is followed by a 300 to 400-unit gap,
  so tanks and cars can still cross country. Roads keep their carriageway clear. Lanes get
  hedges set back 250 units from the verge, with small roadside cover (ruined wall stubs, log
  piles, boulders) between the hedge and the road.
- Rooms get 2 to 4 interior cover features (copses, haystacks, ruined walls, log piles, boulders,
  a field tree).
- Nothing is placed near roads, the river and its crossings, bridges, site compounds,
  strongpoints or building plots.

The target, measured along the straight line between linked capture points, is a median
distance to hard cover of 300 units or less and no stretch longer than 2,000 units without cover
within 400 units.

---

## 9f. Capture-Site Compounds and Furnished Interiors (Iron Valley example)

In Iron Valley (`showcase/compounds.rs`), every capture point sits inside a compound rather
than on an open road:

- **Inner ring:** a walled churchyard, a manor courtyard, a mill, customs or depot yard, a
  market square, or the radar revetments. The capture point is the centre of this ring. On road
  sites the compound frame turns towards the side of the site road with the fewest roads and no
  river, so the capture circle only touches the carriageway at its edge.
- **Outer ring:** building backs, garden or estate walls (world brushes), timber palisades and
  hedgerows. Wherever a road crosses the ring, a vehicle gate opens automatically with gate
  pillars, and each ring also has footpath gates. Barrier chunks that land on a road, the river,
  a bridge or a building are dropped, so the building closes the line instead.
- **Cover:** at least a dozen hard-cover objects within 600 units of the capture point (low
  walls, carts, wells, troughs, tombs, market stalls, crates, sandbags, rubble with collision).
  Hand-placed cover is topped up automatically.
- **Slots:** `compound_slots()` returns sheltered spots for a command post, MG42 nests (inside
  vehicle gates, with standing room behind), cabinets, and forward spawn groups 800 to 1,200
  units out.

Walls and pieces are pushed into `Terrain::obstacles`, so scatter, dressing and spawns avoid
them. Every building and piece is validated and nudged, then skipped if it still doesn't fit,
so moving a site or a road never forces geometry onto a road.

**Interiors** are furnished from each building `.glb`'s own `col_*` hulls, which works for any
enterable model without hand-written layout tables:

- `col_*floor*` hulls become rooms.
- Full-height hulls are walls. Partitions inside a room are valid backs for furniture.
- Gaps at floor level in the perimeter walls are doors, and nothing is placed within 64 units
  of them.
- Stair hulls keep a 72-unit landing clear.
- Known lanes stay clear: the barn drive-through and the mill's door lane, shaft and pit wheel.

Furniture comes from generated `models/ironvalley/cmp_*.glb` models (tables, beds, wardrobes,
dressers, bookshelves, stoves, benches, pews, altar, workbenches and racks). They are built from
boxes textured with stock W:ET shaders referenced by name, with `col_*` hulls. Stock pak0 chairs,
lamps, vases, baskets and books are referenced by path; their bounds are hard-coded in
`showcase/stock.rs` (`COMPOUND_MODELS`).

---

## 10. Command Map, Levelshot, Validation & Shipping

- **Command map:** Set `command_map = "auto"` (or omit it when heightfield tiles exist) to synthesize a north-up hill-shaded `levelshots/<map>_cc.tga` automatically from terrain elevation, splat maps, sunlight, and solid brushwork.
- **Map preview (levelshot)** — Choose a HUD-free view with one recognizable landmark near the center. The [levelshot tool](../../tools/make_levelshot.sh) crops it to a square and applies the classic 256×256 monochrome print, grain and worn paper border. Run it from the repository root with ImageMagick installed.

  ```sh
  mkdir -p maps/my_map/src/levelshots
  tools/make_levelshot.sh landmark.png maps/my_map/src/levelshots/my_map.png
  ```

  The pack includes this PNG directly. Keep the `_cc` suffix for the separate overhead command map. For conversion to `levelshots/<map>.tga` instead, set `levelshot = "assets/loading.png"` under `[world]` with a PNG, JPG or TGA source.
- **Arena script** — The modkit generates `scripts/<map>.arena` from `title`, `description`, `gametypes`, `timelimit`, `axis_respawntime` and `allied_respawntime` unless you supply your own under `src/scripts/<map>.arena`.
- **Round duration** — On Native worlds without territories, the server uses the matching arena's
  `timelimit` in minutes after warmup. The modkit writes 20 minutes by default. An explicit server
  `timelimit` takes precedence across maps, including `0` for no limit. Territory maps keep their
  own clock. Older servers through v0.3.4 need an explicit `sets timelimit 35` (or your chosen
  duration) before each `map` command in the rotation.
- **Fast iteration:** Use `etgold-modkit build --loose /tmp/etgold_dev/etmain --watch ./my_first_map` while editing; only changed files are rewritten on disk.
- **Budget & asset check:** Run `etgold-modkit validate ./my_first_map` before release to verify zero missing assets (props, LODs, material normal/ORM textures, `egw_objective` built/unbuilt/destroyed models, `egw_carryable` models, `requires_objectives` references, custom `vo_*` sound files, `target_speaker` `noise` clips, `sound/maps/<map>.sps` speaker scripts, and custom vehicle assets — all honoring `allow_stock_models` and `allow_stock_paths`), inspect budget percentages, and catch oversized `.glb`s or large props missing `col_*` hulls.
- **Shipping** — Bump `version` in `pack.toml` to track the revision. The archive filename stays
  `<name>.pk3` across revisions, using the name from `[pack]`. Run
  `etgold-modkit build ./my_first_map --out ./dist` and copy `dist/my_first_map.pk3` into your
  server's `etmain/` or `fs_game` directory. Move older versioned copies out of that directory
  so the server loads only the current map.
