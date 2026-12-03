# Iron Valley (128-Player `.egw` Showcase Map)

Original ETGold World (`.egw`) 128-player showcase map built to demonstrate large tiled terrain,
linked territory control, multi-crew drivable vehicles, prop collision, HLOD clustering, and
server/client `CollisionWorld` parity (issues #56, #84, #85).

Everything in the pack — terrain, splat maps, layer textures, command map, buildings, trees,
rocks, vehicles and collision — is generated procedurally and deterministically by
`etgold_modkit::showcase` (100% original content, zero copyrighted W:ET assets).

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
- **Props:** ~2,600 trees (pines, oaks, birches) in noise-masked groves, woodland, tree lines
  and orchards; ~600 boulders on slopes, ridges and the rim; ~640 bushes; ~80 structures.
  Trees, rocks and bushes reference an LOD1 via `lod_models`; buildings are HLOD-clustered per
  site and marked `gameplay_occluder`.
- **Textures:** seamless `512²` dirt / grass / rock / gravel layer textures
  (`textures/iron_valley/*.tga`), per-tile RGBA splat maps (`maps/iron_valley/splat_N.tga`,
  channels in `material_layers` order: dirt, grass, rock, gravel) and a `1024²` hill-shaded
  command map (`levelshots/iron_valley_cc.tga`, north up, aligned to the world bounds).

## Buildings and `col_*` collision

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

## Compiling with `etgold-modkit`

`maps/iron_valley/` has no `pack.toml`: `etgold-modkit build` recognises it as a built-in
procedurally generated world (`etgold_modkit::showcase::compile_iron_valley`) and writes
`iron_valley.pk3` containing `maps/iron_valley.egw`, the 16 `tile_*.ehf` heightfields and
`splat_*.tga` maps, layer textures, the command map, `scripts/iron_valley.arena`, vehicle
`.glb` models and all prop `.glb` models (~10 MB, ~3 s):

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
