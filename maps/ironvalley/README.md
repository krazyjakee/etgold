# Iron Valley (128-Player `.egw` Showcase Map)

ETGold World (`.egw`) 128-player showcase map built to demonstrate large tiled terrain, linked
territory control, multi-crew drivable vehicles, prop collision, HLOD clustering, and
server/client `CollisionWorld` parity (issues #56, #84, #85), dressed to look like an original
Wolfenstein: Enemy Territory map (#138).

**Assets.** ETGold clients always mount the stock `pak0.pk3`, so Iron Valley *references* stock
W:ET textures, shaders, models and the sky by VFS path and ships **only original data**:
terrain heightfields, splat maps, the command map, entity / brush layout, collision, and
authored Blender static prop `.glb` pairs (LOD0 + LOD1) under
[`maps/ironvalley/props/`](./props/README.md) whose stock materials reference W:ET shaders by
VFS name (with 100% original embedded PBR textures only where needed, such as `camo_net_canopy`,
`tarp_cargo_stack`, and `tree_slim`). No `pak0.pk3` file (image, model or shader) is copied into
the pack, and building the pack never reads `pak0.pk3` (stock terrain averages and model bounds
are hard-coded in `crates/etgold-modkit/src/showcase/stock.rs`). Everything is assembled
deterministically by `etgold_modkit::showcase`.

## Layout Overview

- **World footprint:** `49,152 × 49,152` id units (`±24,576` on X and Y, ~1.5 × 1.5 km at
  32 id units/m), inside the `±40,000` recommended ETGold World precision band. Play happens
  inside the mountain rim (see **Play-area bounds**).
- **4×4 tiled terrain & river water:** sixteen `12,288 × 12,288` 16-bit `EHF1` tiles
  (`maps/ironvalley/tile_0.ehf` … `tile_15.ehf`, row-major from the south-west corner) at
  `193 × 193` samples (64-unit spacing, elevation `-512..+3,584`), cut from one global grid so
  borders are seamless. Domain-warped fBm rolling hills, ridged-multifractal crests, elevated HQ
  plateaus (`Z = +580`), a steep craggy Radar Hill bastion, Hill 214 behind the Rail Depot,
  rocky village bluffs, a perimeter Alpine mountain rim with north/south river gorges, and a
  meandering water-filled river (`Z = +64`, `CONTENTS_WATER` brushes textured with
  `textures/liquids_sd/siwa_water`) flowing north–south through the middle.
- **Roads:** a central highway linking both HQs through Millford, north and south roads through
  the villages and farms, village lanes, a switchback track up Radar Hill and a spur into the
  Rail Depot. Road profiles are smoothed and grade-limited (`<= 15%`) with flat carriageways.
- **River crossings** (`showcase/river.rs`): three concrete road bridges (the Millford span is a
  destructible objective), two permanent timber footbridges, a walkable weir crest, three
  wadeable fords on gravel bars, a wrecked rail bridge below the Rail Depot, graded pebble
  beaches as bank exits, towpath ledges under the road bridges, and engineer-built assault
  footbridges.
- **Fieldcraft** (`showcase/fieldcraft.rs`): the open valley floor is broken into
  `1,500–3,000`-unit "rooms" by a jittered parcel lattice. Each parcel is a wood with crisp
  edges and a bush skirt or a field room bounded by hedgerows (`hedgerow` / `hedgerow_gap`,
  sight-blocking), dry-stone walls or tree belts, every run followed by a vehicle-sized gap.
  Field rooms get copses, haystacks, ruined walls, log piles and boulders as cover.
- **9 territories / 12 links.** Millford is reached only through the villages and farms;
  Radar Hill and the Rail Depot are optional outer flank chains:

  | Territory | Capture point(s) | Compound |
  |-----------|------------------|----------|
  | `axis_hq` (Axis HQ) | – | elevated plateau: 4 `hq_garage` motor pools, 2 front bunkers, watchtowers, radio mast, camo canopies, rear palisade, revetted vehicle lanes, dragon's-teeth line |
  | `westbrook` (Westbrook Village) | A, `r=440` | walled churchyard, village houses, garden walls and alleys |
  | `kesselfeld` (Kesselfeld Farm) | A, `r=420` | manor-farm courtyard, farmhouse, barns, orchard, fenced fields |
  | `radar_hill` (Radar Hill) | A, `r=460` | summit bunker complex: concrete revetments around the radar dish, outer parapet ring, three bunkers, watchtowers, radio mast |
  | `millford` (Millford Crossing) | A (west bank) and B (east bank), `r=420` | two-bank river town: the watermill yard west, customs yard east, the destructible highway bridge between them |
  | `rail_depot` (Rail Depot) | A, `r=480` | depot yard: warehouses, loading platform, twin sidings with rolling stock, palisade, fuel pumps |
  | `hollow_farm` (Hollow Farm) | A, `r=420` | manor-farm courtyard, farmhouse, barns, orchard |
  | `eastvale` (Eastvale Village) | A, `r=440` | walled churchyard, village houses, garden walls |
  | `allies_hq` (Allied HQ) | – | mirror of the Axis HQ |

  Links: `axis_hq`–`westbrook`, `axis_hq`–`kesselfeld`, `westbrook`–`radar_hill`,
  `westbrook`–`millford`, `kesselfeld`–`rail_depot`, `kesselfeld`–`millford`,
  `radar_hill`–`hollow_farm`, `rail_depot`–`eastvale`, `millford`–`hollow_farm`,
  `millford`–`eastvale`, `hollow_farm`–`allies_hq`, `eastvale`–`allies_hq`.

  Each compound (`showcase/compounds.rs`) has an inner ring (churchyard, courtyard, mill yard,
  customs yard, depot yard or radar revetments) around a capture point set off the carriageway,
  an outer ring of building backs, garden walls and palisades with vehicle and footpath gates,
  a dozen or more pieces of hard cover around the capture point, and furnished interiors.
- **Full 9-sector lattice:** all sectors including `radar_hill` and `rail_depot`, their links,
  capture points, and objectives are always active regardless of player count.
- **Strongpoints:** 17 minor fortified positions splitting the long hops across the valley
  (Schäferkopf Post, Ziegelei Trench, Krähenwald Picket, North Bridgehead, Lindenhöhe Outpost,
  Schotterhang Nest, Feldkreuz Strongpoint, Mühlgraben Post, Hasenheide Redoubt, Pappelreihe Post,
  Rail Cutting, Rebenhang Post, Eastvale Knoll, Funkerhöhe Lookout, Birkenschlag Post,
  Schleusenwacht, and Hohlweg Bunker), each on a flat pad facing its threat axis, with a sandbag
  arc and wings, an MG42 behind the bags and a health + supply cabinet pair at the rear (owned by
  the region's holder).
- **Props:** the authored Blender prop archetypes under [`maps/ironvalley/props/`](./props/README.md)
  (LOD0 + LOD1) are placed across the valley: thousands of trees, bushes, ferns, reeds, rocks
  and fallen logs, enterable buildings (`house`, `cottage`, `farmhouse`, `barn`, `warehouse`,
  `church`, `hq_garage`, `watermill`), fortifications (`bunker`, `watchtower`, `radio_mast`,
  `camo_net_canopy`, `timber_palisade`), hedgerows, Rail Depot rolling stock and tracks, and
  military / rural dressing (`tarp_cargo_stack`, `supply_crate`, `fuel_drum`, `field_generator`,
  `road_signpost`, `timber_log_pile`, `wooden_fence`, `haystack`, `stone_wall_ruined`). Buildings
  and boxcars are HLOD-clustered per site and marked `gameplay_occluder`.
- **Interior dressing:** every enterable building is furnished from its own `col_*` hulls
  (`showcase/compounds/interiors.rs`) and then dressed by story (family home, billet, company HQ,
  aid post, sniper's nest): pictures, maps, signs and clocks on the walls, lamps and chain hoists
  from the ceilings, meals and field kit on the tables, rugs and debris on the floor, and
  wall-hugging story props. Everything is non-solid or stands against a wall, so doorways, window
  bays, stairs and walking lines stay clear. Plan and prop list:
  [`props/INTERIOR_DRESSING.md`](./props/INTERIOR_DRESSING.md); authored decor `.glb`s are
  optional and load when present (`showcase/compounds/decor.rs`).
- **Set dressing (stock models):** `sandbag1_45.md3` walls, `dragon_teeth_wils.md3` lines,
  `supplystands/stand_ammo` / `stand_health` at every cabinet, `portable_radar_sd` field stations
  at both HQs, `barbwire.mdc` and `pak75_sd/pak75.md3` at bunkers, `debris/rubble*` / `brick6`,
  `barrel_a.mdc`, `spool_sd/spool.md3` and burnt-out `blitz_sd/blitzbody_damaged` lorries, plus
  stock furniture in the compound interiors.
- **Terrain textures:** stock temperate layers by name (`temperate_sd/dirt3`,
  `temperate_sd/grass_dense1`, the `rocks_sd/rock_temperate2_big` alpine rock and
  `temperate_sd/rock_graynoise` gravel), blended by original per-tile RGBA splat maps
  (`maps/ironvalley/splat_N.tga`). A `1024²` hill-shaded command map
  (`levelshots/ironvalley_cc.tga`, north up) is generated in the same palette.
- **Ground grass:** five GPU grass layers (meadow, verge, dry tussock, woodland undergrowth,
  riverbank sedge) on stock `models/foliage/grassfoliage*` cards, authored as data in
  [`grass.toml`](grass.toml) (`[[world.grass]]` schema) plus a generated grass mask
  (`maps/ironvalley/grass_map.tga`).

## Gameplay entities

Everything below is laid out by `showcase/objectives.rs` from the terrain and the compound
slots, never from fixed world coordinates (keys: `docs/modding/world-authoring.md` §9).

- **HQ spawns (64 per team):** `team_CTF_redspawn` / `team_CTF_bluespawn` in three kinds of
  cover: two rows of three inside each of the four motor-pool garage bays (24), eight behind
  each front bunker's blast shield (16) and two sandbagged spawn lines either side of the
  highway (24), each line with a stacked sandbag wall in front, a side wall, a supply dump and
  a health + supply cabinet pair (`team` = the HQ's team) on its highway side.
- **HQ guns and vehicles:** two team-locked `misc_mg42`s behind the front sandbag nests flanking
  the highway gate; 3 tanks and 3 transport trucks on the revetted vehicle lanes and 3
  `light_car` pads per team.
- **Forward spawns:** `info_player_deathmatch` in 2–3 groups of 4–6 per capture point,
  800–1,200u from it (never inside the capture radius), inside the owning region, off roads and
  out of buildings. Every group is sheltered by terrain or a building towards the capture point,
  or gets a stacked sandbag wall in front of it. They belong to whoever owns the region; in
  villages, farms and Millford they also need that region's command post to be built.
- **Objectives (`egw_objective`, all `team "owner"`, rebuildable):**
  - `radar_dish`: the Radar Hill dish (`radar_dish_large.glb`, wrecked
    `radar_dish_large_destroyed.glb`), destructible, effect `radar_intel` (the holder sees
    enemies in regions next to its own on the command map while the dish stands).
  - `depot_fuel`: the Rail Depot fuel pumps (`depot_fuel_pumps.glb` / `_destroyed`), effect
    `vehicle_depot`. They gate the depot's region-owned tank and light car pads
    (`objective_id "depot_fuel"`).
  - `cp_<site>`: a constructible `command_post` (`command_post.glb`, unbuilt
    `command_post_unbuilt.glb`) in Westbrook, Kesselfeld, Hollow Farm, Eastvale and on both
    Millford banks.
  - `millford_bridge`: the central highway bridge span, effect `bridge` (see `river.rs`).
- **MG42s:** 1–2 per compound across the 8 capture sites, one per strongpoint (17), and two per
  HQ (4) — up to 37 in total, under the 48-gun cap.
- **Cabinets:** `misc_cabinet_health` / `misc_cabinet_supply` pairs at the HQs, strongpoints,
  Millford, the Rail Depot and the compound cabinet slots; each has its stock supply stand.
- **Region-owned vehicles:** a `light_car` pad (`team "owner"` + `region_id`) on the road verge
  of every non-HQ sector (one per Millford bank); the Rail Depot's pads are the fuel-gated tank
  and light car. Trucks stay at the HQs.
- **Intermission camera** overlooking Millford Crossing.

## Play-area bounds, sky and atmosphere

- **Bounds:** worldspawn `egw_bounds_mode "both"` with `egw_bounds_mins` / `egw_bounds_maxs` set
  to the playable rectangle inside the mountain rim (widened to keep both HQ plateaus inside)
  and `egw_bounds_return_secs "10"`: leave it and you have 10 s to return. Invisible
  `CONTENTS_PLAYERCLIP` walls stand 1,024u further out, so nobody walks the rim crest to the
  world edge.
- **Sky:** worldspawn `"sky" "textures/fueldump/fueldumpsky"`, Fuel Dump's broken grey-white
  cloud dome from pak0, drawn by the client's Q3 sky renderer. The sun sits strictly to the
  south (`direction = [0.0, 0.643, -0.766]`, 50° up, perpendicular to the east–west Axis ↔ Allies
  battle axis) with a cool sky ambient so neither team looks into sun glare while advancing and
  the glare disc stays clear of south-facing sightlines.
  (Battery's `sd_batterysky`, used before, is a flat grey overcast by design: an 8×8 grey farbox
  under a uniformly grey cloud layer with a 0.4 grey zenith mask and an 8° sun, so it could not
  match a lit afternoon.)
- **Haze:** no `egw_no_fog`, so the client's aerial-perspective haze
  (`render/egw_world/atmosphere.rs`) fades distant ridges to blue-grey and the valley's scale
  reads; a server `sv_fogDist` still overrides it.

## Buildings and `col_*` collision

Buildings use a coherent European village set: plaster (`town_wall/town_c61a`), rubble-stone
(`town_c38a`) and church-stone (`church_c01dm`) walls, slate / shingle / clay-tile roofs
(`town_roof/roof_c02`, `roof_c03a`, `tobruk_roof_sd/tobruk_roof2`), `town_wood` / `wood` timber
and plank floors, plank barns (`wood/wood_c01`), concrete warehouses with corrugated roofs
(`miltary_wall/concrete_c05`, `mroof_m01a`) and board-formed concrete bunkers
(`miltary_wall/concrete_m01`), all at ET's 0.5 texel scale with world-aligned UVs. Bridges, HQ
revetments, the depot platform and the field walls are world brushes textured with stock
shaders through the `maps/ironvalley.egwsurf` brush-surface companion.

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

### Household details and baked shade

Westbrook assigns occupations in `showcase/compounds/sites.rs`. The planner carries each
assignment with the successfully placed plot. The exterior fittings in `frontages.rs`
and the furniture in `interiors.rs` use that same assignment. Kesselfeld retains its
office and Hollow Farm runs a dairy. When moving a residential doorway, update the
local trail offsets in `showcase/textures.rs` and the frontage clearances together.
The grass mask, terrain blend and command map use the same wear field.

After exporting a house, farmhouse, cottage or Dublon shop, run
`blender -b --factory-startup --python-exit-code 1 -P tools/bake_building_shade.py`
from the repository root. This updates both detail levels for all four buildings.
Only draw nodes named `etg_baked_*` use linear RGB vertex tint. The bake samples the
model's own geometry and the ground plane. Separate map furnishings and moving objects
still rely on runtime shadows.

## Compiling with `etgold-modkit`

`maps/ironvalley/` has no `pack.toml`: `etgold-modkit build` recognises it as a built-in
procedurally generated world (`etgold_modkit::showcase::compile_iron_valley`) and writes
`ironvalley.pk3` containing `maps/ironvalley.egw`, `maps/ironvalley.egwsurf`, the 16
`tile_*.ehf` heightfields and `splat_*.tga` maps, the command map,
`scripts/ironvalley.arena`, vehicle `.glb` models and definitions
(`vehicles/light_car.vehicle.toml`) and all prop `.glb` models (~21 MB, a few seconds). The client needs the stock `pak0.pk3` mounted to draw it:

```bash
cargo run -p etgold-modkit -- build maps/ironvalley --out dist/mods
```

You can also build every mod pack under `mods/` and every built-in world under `maps/` in one
pass via:

```bash
scripts/build_mod_packs.sh dist/mods
```

## Playing Iron Valley

1. Place `ironvalley.pk3` in the `etmain/` directory of your dedicated server's `fs_homepath`
   (or `fs_basepath`) and on clients, or let clients fetch it via FastDL / mirror.
2. Start `etgold-ded` on `ironvalley` (Native mode and `NativeVehicleGameHost` are selected
   automatically from the `.egw` world):

   ```bash
   cargo run --release -p etgold-server --bin etgold-ded -- +set sv_maxclients 128 +map ironvalley
   ```

3. Connect with `etgold-client` (`connect 127.0.0.1`). Legacy W:ET / ET:Legacy clients attempting
   to join a Native 128-player server receive the configured `sv_etgoldRequiredMessage` directing
   them to `https://etgold.app`.
4. In game, press `+activate` (default `F`) near a tank, transport truck or light car to board,
   keys `1`–`7` (or `seat <N>`) to switch seats, `RMB` (`weapalt`) to toggle gunner optic / cab view, and
   `Space` / `C` for handbrake.
