# ETGold World (`.egw`) Community Mapping Guide

This guide walks through creating, iterating on, validating, and shipping an **ETGold World** (`.egw`) map pack using **Blender / Gaea / QGIS**, **TrenchBroom**, and **`etgold-modkit`**.

Classic `.pk3` model/texture override packs are documented in [`mods/README.md`](../../mods/README.md).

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

# Build a versioned .pk3 for distribution (dist/my_first_map_v1.pk3)
cargo run -p etgold-modkit -- build ./my_first_map --out ./dist

# Fast-iteration loose build (skips ZIP compression and unchanged files)
cargo run -p etgold-modkit -- build --loose /tmp/etgold_dev/etmain ./my_first_map

# Watch mode: automatically rebuild loose output when you save in TrenchBroom or Blender
cargo run -p etgold-modkit -- build --loose /tmp/etgold_dev/etmain --watch ./my_first_map
```

Test locally in `etgold-client` using an isolated `fs_homepath` (never touch your production install):

```sh
cargo run -p etgold-client -- +set fs_homepath /tmp/etgold_dev --map my_first_map
```

---

## 2. TrenchBroom Setup

ETGold ships a ready-to-use TrenchBroom game configuration under [`tools/trenchbroom/ETGold/`](../../tools/trenchbroom/ETGold/):

- `GameConfig.cfg` — Quake 3 / Valve 220 brush formats, `±65,536` soft map bounds, and visual transparency tags for `col_*`, `common/caulk`, `common/clip*`, `trigger_*`, and `territory_*`.
- `ETGold.fgd` — Entity definitions for `worldspawn`, spawns, `misc_gltf_prop`, `misc_gamemodel`, `vehicle_spawn`, `light`, `target_speaker`, `trigger_hurt`, inline `func_*` models, and `territory_*` volumes.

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
| `.egw` manifest size | `16 MiB` | `MAX_EGW_MANIFEST_BYTES` |

Run `etgold-modkit validate <pack_dir>` at any time to print your current utilization against every cap.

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
```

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
- **Stock W:ET `.md3` / `.mdc` models:** Enable `allow_stock_models = true` (or add explicit prefixes to `allow_stock_paths`) under `[world]` to reference stock `pak0.pk3` assets without copying copyrighted files. Register compile-time collision hulls via `[world.collision_proxies]`:

```toml
[world]
allow_stock_models = true

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"
```

### Convex `col_*` Collision Convention

Any glTF **node** whose name begins with `col_` (case-insensitive) is compiled at build time into an invisible (`SURF_NODRAW`) `CONTENTS_SOLID` convex brush per triangle primitive and is never drawn by the client:

- Author every `col_*` mesh convex; split L-shapes, walls with doorways, and stairs into separate `col_*` nodes.
- Pieces over `64` welded vertices or `40` hull faces automatically fall back to their oriented AABB box.
- Add an optional surface keyword immediately after `col_` to set footsteps, bullet impacts, and climbing behavior:
  - `col_wood_*`, `col_metal_*`, `col_glass_*`, `col_grass_*`, `col_gravel_*`, `col_snow_*`, `col_roof_*`, `col_rubble_*`, `col_ladder_*` (climbable), `col_slick_*`.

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

### Core Gameplay Entities

- **Player spawns:** `team_CTF_redspawn` (Axis), `team_CTF_bluespawn` (Allies), `info_player_deathmatch`, `info_player_intermission`.
- **Vehicles:** `vehicle_spawn` (`vehicle_type` = `"tank"`, `"transport_truck"`, or any custom `<name>` defined under `vehicles/<name>.vehicle.toml`; `team` = `"axis"` / `"allies"` / `"neutral"`). Set `include_vehicles = true` under `[world]` in `pack.toml` to bundle ETGold's built-in vehicle `.glb` models and canonical `.vehicle.toml` definitions.
- **Territory / Frontline / Conquest:**
  - `territory_region` (brush volume with `region_id`, `region_name`, optional `is_hq_team`)
  - `territory_link` (`from_region`, `to_region` undirected lattice edge)
  - `territory_capture_point` (brush volume or origin linked to `region_id` + `point_name`)
  - `team_hq` (`team` = `"axis"` / `"allies"`, `region_id`)
- **Lighting & Audio:** `light` (`light`, `_color`, `radius`, `style`), `target_speaker` (`noise`, `spawnflags` for looped-on/global, `wait`, `random`, `volume`, `range`).
- **Hazards & Stock Props:** `trigger_hurt` (brush volume with `dmg` and `spawnflags`), `misc_gamemodel` (`.md3`/`.mdc` static/scripted prop with `model`, `skin`, `modelscale`).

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

## 10. Command Map, Levelshot, Validation & Shipping

- **Command map:** Set `command_map = "auto"` (or omit it when heightfield tiles exist) to synthesize a north-up hill-shaded `levelshots/<map>_cc.tga` automatically from terrain elevation, splat maps, sunlight, and solid brushwork.
- **Levelshot & `.arena`:** Point `levelshot = "assets/loading.png"` (`.png`/`.jpg`/`.tga`) to convert and package `levelshots/<map>.tga`. `scripts/<map>.arena` is generated automatically from `title`, `description`, `gametypes`, `timelimit`, `axis_respawntime`, and `allied_respawntime` unless you supply your own under `src/scripts/<map>.arena`.
- **Fast iteration:** Use `etgold-modkit build --loose /tmp/etgold_dev/etmain --watch ./my_first_map` while editing; only changed files are rewritten on disk.
- **Budget check:** Run `etgold-modkit validate ./my_first_map` before release to verify zero missing assets, inspect budget percentages, and catch oversized `.glb`s or large props missing `col_*` hulls.
- **Shipping:** Bump `version` in `pack.toml`, run `etgold-modkit build ./my_first_map --out ./dist`, and copy `dist/<name>_v<version>.pk3` into your server's `etmain/` (or `fs_game`) directory.
