# Iron Valley (128-Player `.egw` Showcase Map)

ETGold World (`.egw`) 128-player showcase map built to demonstrate large tiled terrain, linked
territory control, multi-crew drivable vehicles, prop collision, HLOD clustering, and
server/client `CollisionWorld` parity (issues #56, #84, #85), dressed to look like an original
Wolfenstein: Enemy Territory map (#138).

**Assets.** ETGold clients always mount the stock `pak0.pk3`, so Iron Valley *references* stock
W:ET textures, shaders, models and the sky by VFS path and ships **only original data**:
terrain heightfields, splat maps, the command map, entity / brush layout, collision, and
34 authored Blender static prop `.glb` pairs (LOD0 + LOD1) under
[`maps/iron_valley/props/`](./props/README.md) whose stock materials reference W:ET shaders by
VFS name (with 100% original embedded PBR textures only where needed, such as `camo_net_canopy`,
`tarp_cargo_stack`, and `tree_slim`). No `pak0.pk3` file (image, model or shader) is copied into
the pack, and building the pack never reads `pak0.pk3` (stock terrain averages and model bounds
are hard-coded in `crates/etgold-modkit/src/showcase/stock.rs`). Everything is assembled
deterministically by `etgold_modkit::showcase`.

## Layout Overview

- **World footprint:** `49,152 × 49,152` id units (`±24,576` on X and Y, ~1.5 × 1.5 km at
  32 id units/m), inside the `±40,000` recommended ETGold World precision band.
- **4×4 tiled terrain & river water:** sixteen `12,288 × 12,288` 16-bit `EHF1` tiles
  (`maps/iron_valley/tile_0.ehf` … `tile_15.ehf`, row-major from the south-west corner) at
  `193 × 193` samples (64-unit spacing, elevation `-512..+3,584`), cut from one global grid so
  borders are seamless. Domain-warped fBm rolling hills, ridged-multifractal crests, elevated HQ
  plateaus (`Z = +580`), a steep craggy Radar Hill bastion (`Z ≈ +1,060`), Hill 214 behind the
  Rail Depot, rocky village bluffs, a perimeter Alpine mountain rim with north/south river gorges,
  and a meandering water-filled river (`Z = +64`, 48 seamless `CONTENTS_WATER` brushes textured
  with `textures/liquids_sd/siwa_water`) flowing north–south through the middle.
- **Roads:** a central highway linking both HQs through Millford, north and south roads through
  the villages and farms, four village lanes, a curving switchback track up Radar Hill, and a
  spur into the Rail Depot. Road profiles are smoothed and grade-limited (`<= 15%`; terrain
  normal `z >= 0.98` along every centre line) with flat carriageways blended into the terrain.
  Three concrete bridges (deck, parapets, centre pier plunging into the river) span the water.
- **9 territories / 16 links:**

  | Territory | Centre (x, y) | Contents |
  |-----------|---------------|----------|
  | `axis_hq` (Axis HQ) | `(-19,456, 0)` | elevated plateau, 4 concrete `hq_garage` motor shelters, radio mast, camo canopies, rear timber palisade, bunkers, watchtowers, 64 `team_CTF_redspawn`, 3 tank + 3 truck pads |
  | `westbrook` | `(-11,200, 8,600)` | church + 8 village buildings around square, capture point A (`r=440`), 12 forward spawns |
  | `kesselfeld` | `(-11,400, -8,400)` | farmhouse, barns, orchard, fenced plowed fields, capture point A (`r=420`), 12 forward spawns |
  | `radar_hill` | `(2,800, 15,400)` | craggy summit bunkers, watchtowers, giant `radar_dish_large` + `radio_mast`, camo canopies, capture point A (`r=460`), 12 forward spawns |
  | `millford` | `(-960, 200)` / `(1,489, -200)` | two-bank bridgehead town, square crates/signposts, points A & B (`r=420`), 24 forward spawns |
  | `rail_depot` | `(-4,000, -15,400)` | gravel yard beside south bend, warehouses, freight-loaded platform, twin `rail_track` sidings with buffer stops, boxcars, gondolas & flatcar, timber palisade, bunker, towers, radio mast, capture point A (`r=480`), 11 forward spawns |
  | `hollow_farm` | `(11,400, 8,400)` | farmhouse, barns, orchard, fenced plowed fields, capture point A (`r=420`), 12 forward spawns |
  | `eastvale` | `(11,200, -8,600)` | church + 8 village buildings around square, capture point A (`r=440`), 12 forward spawns |
  | `allies_hq` (Allies HQ) | `(19,456, 0)` | elevated plateau, 4 concrete `hq_garage` motor shelters, radio mast, camo canopies, rear timber palisade, bunkers, watchtowers, 64 `team_CTF_bluespawn`, 3 tank + 3 truck pads |

  Links: each HQ ↔ its village, farm and `millford`; every village / farm ↔ `millford`;
  `radar_hill` ↔ `westbrook`, `hollow_farm`, `millford`; `rail_depot` ↔ `kesselfeld`,
  `eastvale`, `millford`.
- **Spawns:** 64 per team on each HQ plateau, 11–12 tactical off-road covered
  `info_player_deathmatch` forward spawns flanking every capture site (95 total across the 7
  contested sectors, all clear of roads, buildings and water and strictly inside their owning
  territory AABBs), plus an intermission camera overlooking Millford Crossing.
- **Props:** All 34 authored Blender prop archetypes under [`maps/iron_valley/props/`](./props/README.md)
  (LOD0 + LOD1) are bundled and placed across the valley: ~2,600 trees (`tree_tall`, `tree_wide`,
  `tree_round`, `tree_large`, `tree_slim`), ~600 boulders (`rock_boulder`, `rock_slab`, `rock_mossy`),
  ~600 bushes (`bush_round`, `bush_low`), enterable buildings (`house`, `cottage`, `farmhouse`,
  `barn`, `warehouse`, `church`, `hq_garage`), fortifications (`bunker`, `watchtower`,
  `radar_dish_large`, `radio_mast`, `camo_net_canopy`, `timber_palisade`), Rail Depot rolling stock
  and tracks (`rail_track`, `rail_buffer_stop`, `rail_boxcar`, `rail_gondola`, `rail_flatcar`), and
  military/rural dressing (`tarp_cargo_stack`, `supply_crate`, `fuel_drum`, `road_signpost`,
  `timber_log_pile`, `wooden_fence`). Every authored prop references its `_lod1.glb` via
  `lod_models`; buildings and boxcars are HLOD-clustered per site and marked `gameplay_occluder`.
- **Set dressing (stock models):** `miltary_trim/sandbag1_45.md3` sandbag walls,
  `dragon_teeth_wils.md3` lines, `supplystands/stand_ammo` / `stand_health`, and portable
  `portable_radar_sd` field stations at both HQs, `barbwire.mdc` and `pak75_sd/pak75.md3` at the
  bunkers, `debris/rubble*` / `brick6` against village walls, `furniture/barrel/barrel_a.mdc`,
  `spool_sd/spool.md3` and burnt-out `blitz_sd/blitzbody_damaged` lorries in farm and depot yards.
- **Terrain textures:** stock temperate set aligned with the Iron Valley concept art, by name:
  `temperate_sd/dirt3` (plowed soil, road shoulders, earthy riverbanks), `grass_dense1` (meadows
  and pastures), `rock_grayvar` (craggy cliffs on Radar Hill, HQ bluffs, Westbrook ridge and the
  mountain rim) and `rock_graynoise` (pale gravel roads, village squares, HQ / Rail Depot yards
  and pebbly river shingle), blended by original per-tile RGBA splat maps
  (`maps/iron_valley/splat_N.tga`, channels in `material_layers` order: dirt, grass, rock,
  gravel). A `1024²` hill-shaded command map (`levelshots/iron_valley_cc.tga`, north up, aligned
  to the world bounds) is generated in the same palette.
- **Ground grass:** five GPU grass layers (meadow, verge, dry tussock, woodland undergrowth,
  riverbank sedge) on stock `models/foliage/grassfoliage*` / `plants_sd/grass_green1` cards,
  authored as data in [`grass.toml`](grass.toml) using the public `[[world.grass]]` schema
  (terrain materials picked by name) plus a generated world grass mask
  (`maps/iron_valley/grass_map.tga`: growth, verge, moisture).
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
