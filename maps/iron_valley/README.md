# Iron Valley (128-Player `.egw` Showcase Map)

ETGold World (`.egw`) 128-player showcase map built to demonstrate large tiled terrain, linked
territory control, multi-crew drivable vehicles, prop collision, HLOD clustering, and
server/client `CollisionWorld` parity (issues #56, #84, #85), dressed to look like an original
Wolfenstein: Enemy Territory map (#138).

**Assets.** ETGold clients always mount the stock `pak0.pk3`, so Iron Valley *references* stock
W:ET textures, shaders, models and the sky by VFS path and ships **only original data**:
terrain heightfields, splat maps, the command map, entity / brush layout, collision, and
procedural prop geometry (`.glb`) whose glTF material *names* are stock shader paths. No
`pak0.pk3` file (image, model or shader) is copied into the pack, and building the pack never
reads `pak0.pk3` (stock texture sizes, colours and model bounds are hard-coded in
`crates/etgold-modkit/src/showcase/stock.rs`). Everything is generated deterministically by
`etgold_modkit::showcase`.

## Layout Overview

- **World footprint:** `49,152 × 49,152` id units (`±24,576` on X and Y, ~1.5 × 1.5 km at
  32 id units/m), inside the `±40,000` recommended ETGold World precision band.
- **4×4 tiled terrain:** sixteen `12,288 × 12,288` 16-bit `EHF1` tiles
  (`maps/iron_valley/tile_0.ehf` … `tile_15.ehf`, row-major from the south-west corner) at
  `193 × 193` samples (64-unit spacing, elevation `-512..+3,584`), cut from one global grid so
  borders are seamless. Domain-warped fBm rolling hills, ridged-multifractal crests, designed
  hills and corridor ridges, a perimeter mountain rim and a meandering river channel running
  north–south through the middle.
- **Roads:** a central highway linking both HQs through Millford, north and south roads through
  the villages and farms, four village lanes, and tracks up Radar Hill and into the Rail Depot.
  Road profiles are smoothed and grade-limited (`<= 15%`; terrain normal `z >= 0.94` along every
  centre line) with flat carriageways blended into the terrain. Three concrete bridges (deck,
  parapets, centre pier as world brushes) cross the open river bed.
- **9 territories / 16 links:**

  | Territory | Centre (x, y) | Contents |
  |-----------|---------------|----------|
  | `axis_hq` (Axis HQ) | `(-19,456, 0)` | plateau, 64 `team_CTF_redspawn`, 3 tank + 3 truck pads |
  | `westbrook` | `(-11,264, 8,704)` | church + 8 village buildings, capture point A |
  | `kesselfeld` | `(-11,776, -8,192)` | farmhouse, barns, granary, orchard, fields |
  | `radar_hill` | `(3,300, 15,600)` | hilltop bunkers, watchtowers, sandbags |
  | `millford` | `(-1,729, 500)` / `(1,650, -500)` | river town on both banks, points A and B |
  | `rail_depot` | `(-4,600, -15,600)` | warehouses, loading platform, bunker, towers |
  | `hollow_farm` | `(11,776, 8,192)` | farmhouse, barns, granary, orchard, fields |
  | `eastvale` | `(11,264, -8,704)` | church + 8 village buildings |
  | `allies_hq` (Allies HQ) | `(19,456, 0)` | plateau, 64 `team_CTF_bluespawn`, 3 tank + 3 truck pads |

  Links: each HQ ↔ its village, farm and `millford`; every village / farm ↔ `millford`;
  `radar_hill` ↔ `westbrook`, `hollow_farm`, `millford`; `rail_depot` ↔ `kesselfeld`,
  `eastvale`, `millford`.
- **Spawns:** 64 per team on each HQ plateau, 8 neutral `info_player_deathmatch` forward spawns
  on the road through every contested square (usable by the owning team), an intermission camera
  over Millford.
- **Props:** ~2,600 trees in noise-masked groves, woodland, tree lines and orchards; ~600
  boulders on slopes, ridges and the rim; ~640 bushes; ~80 structures. Trees are ET-style
  crossed leaf cards (`models/mapobjects/tree_temperate_sd/leaves_temperate1..3`, alpha-tested
  through their stock shaders) around a `trunk_temperate` trunk; bushes use
  `leaves_temperate2` / `plants_sd/grass_green1` cards; rocks wear
  `rocks_sd/rock_temperate2_big`. Trees, rocks and bushes reference an LOD1 via `lod_models`;
  buildings are HLOD-clustered per site and marked `gameplay_occluder`. Authored Blender prop sources and `.glb` assets live under
  [`maps/iron_valley/props/`](./props/README.md).
- **Set dressing (stock models):** `miltary_trim/sandbag1_45.md3` sandbag walls,
  `dragon_teeth_wils.md3` lines and `supplystands/stand_ammo` / `stand_health` at both HQs,
  `barbwire.mdc` and a `pak75_sd/pak75.md3` at the bunkers, the Radar map's
  `portable_radar_sd` dish on Radar Hill, `debris/rubble*` / `brick6` against village walls,
  `furniture/barrel/barrel_a.mdc`, `spool_sd/spool.md3` and burnt-out
  `blitz_sd/blitzbody_damaged` lorries in farm and depot yards.
- **Terrain textures:** the Radar / temperate set, by name: `temperate_sd/master_grass_dirt3`
  (dirt), `grass_dense1` (grass), `rock_ugly_brown` (rock) and `dirt_m03icmp_brown` (roads and
  river bed), blended by original per-tile RGBA splat maps (`maps/iron_valley/splat_N.tga`,
  channels in `material_layers` order: dirt, grass, rock, gravel). A `1024²` hill-shaded command
  map (`levelshots/iron_valley_cc.tga`, north up, aligned to the world bounds) is generated in
  the same palette.
- **Sky and sun:** worldspawn `"sky" "textures/skies/sd_batterysky"` (Battery's cloud dome over
  the Würzburg farbox), drawn by the client's Q3 sky renderer; an afternoon sun from the
  north-west in the sky's `q3map_sun` colour.

## Buildings and `col_*` collision

Buildings use a coherent European village set: plaster (`town_wall/town_c61a`), rubble-stone
(`town_c38a`) and church-stone (`church_c01dm`) walls, slate / shingle / clay-tile roofs
(`town_roof/roof_c02`, `roof_c03a`, `tobruk_roof_sd/tobruk_roof2`), `town_wood` / `wood` timber
and plank floors, plank barns (`wood/wood_c01`), concrete warehouses with corrugated roofs
(`miltary_wall/concrete_c05`, `mroof_m01a`) and board-formed concrete bunkers
(`miltary_wall/concrete_m01`), all at ET's 0.5 texel scale with world-aligned UVs. Bridges, HQ
revetments, the depot platform and the field walls are world brushes textured with stock
shaders through the `maps/iron_valley.egwsurf` brush-surface companion.

Houses, cottages, farmhouses, barns, warehouses and churches are enterable: doorways at least
80 × 112 units, open window bays, floor slabs, pitched roofs, and in two-storey buildings a
staircase (16-unit risers, one walkable ramp hull) up to the upper floor. Bunkers have firing
slits and a rear entrance behind a blast wall; watchtowers have a climbable ladder and hatch.

Collision is authored inside each `.glb` as mesh nodes named `col_*`. At build time
`etgold_modkit::world::compile_world` turns every primitive of every `col_*` node of every
placed instance into one convex `CONTENTS_SOLID` brush (convex hull of its vertices, node and
instance transform applied, axial bevel planes added, every face `SURF_NODRAW`). An optional
keyword after the prefix sets footstep / gameplay surface flags (`col_wood_*`, `col_metal_*`,
`col_roof_*`, `col_ladder_*`, …). Keep each `col_*` piece convex. The convention works for any
modkit-built world whose prop models are available at compile time (see
`crates/etgold-modkit/src/prop_collision.rs`).

Stock `.md3` / `.mdc` dressing cannot carry `col_*` nodes, so the showcase registers a small
collision-only `.glb` (one `col_<keyword>` box sized from the measured stock bounds, trimmed
for the PaK 75, radar and spool) under each stock model path in `model_sources`. Every placed
instance therefore gets a convex `SURF_NODRAW` hull brush like any other prop; these `.glb`s
exist only during the build and are never packaged. Debris, barbed wire and the radar head are
non-solid.

## Compiling with `etgold-modkit`

`maps/iron_valley/` has no `pack.toml`: `etgold-modkit build` recognises it as a built-in
procedurally generated world (`etgold_modkit::showcase::compile_iron_valley`) and writes
`iron_valley.pk3` containing `maps/iron_valley.egw`, `maps/iron_valley.egwsurf`, the 16
`tile_*.ehf` heightfields and `splat_*.tga` maps, the command map,
`scripts/iron_valley.arena`, vehicle `.glb` models and all generated prop `.glb` models
(~8 MB, ~3 s). The client needs the stock `pak0.pk3` mounted to draw it:

```bash
cargo run -p etgold-modkit -- build maps/iron_valley --out dist/mods
```

You can also build every mod pack under `mods/` and every built-in world under `maps/` in one
pass via:

```bash
scripts/build_mod_packs.sh dist/mods
```

## Playing Iron Valley

1. Place `iron_valley.pk3` in the `etmain/` directory of your dedicated server's `fs_homepath`
   (or `fs_basepath`) and on clients, or let clients fetch it via FastDL / mirror.
2. Start `etgold-ded` on `iron_valley` (Native mode and `NativeVehicleGameHost` are selected
   automatically from the `.egw` world):

   ```bash
   cargo run --release -p etgold-server --bin etgold-ded -- +set sv_maxclients 128 +map iron_valley
   ```

3. Connect with `etgold-client` (`connect 127.0.0.1`). Legacy W:ET / ET:Legacy clients attempting
   to join a Native 128-player server receive the configured `etgold_required_message` directing
   them to `https://etgold.app`.
4. In game, press `+activate` (default `F`) near a tank or transport truck to board, keys `1`–`7`
   (or `seat <N>`) to switch seats, `RMB` (`weapalt`) to toggle gunner optic / cab view, and
   `Space` / `C` for handbrake.
