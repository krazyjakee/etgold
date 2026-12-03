# Iron Valley (128-Player `.egw` Showcase Map)

Original ETGold World (`.egw`) 128-player showcase map built to demonstrate tiled terrain
heightfields, linked territory control, multi-crew drivable vehicles, HLOD prop clustering, and
server/client `CollisionWorld` parity (Issue #56).

All terrain heightfield data, collision brushes, vehicle models, and `.glb` props are 100%
original content (zero copyrighted W:ET assets).

## Layout Overview

- **World Footprint:** `16,384 × 16,384` id units (`±8,192` on X and Y, ~512 × 512 m at
  32 id units/m), inside the `±40,000` recommended ETGold World precision band and `±65,536` hard
  bound.
- **2×2 Tiled Terrain Heightfield:** Four `8,192 × 8,192` 16-bit `EHF1` heightfield tiles
  (`maps/iron_valley/tile_0.ehf` through `tile_3.ehf`), each sampled at `65 × 65` (`128`-unit grid
  spacing, elevation range `-192..+1,024`) with seamless boundary continuity across `x = 0` and
  `y = 0`. Features flanking valley rims, contested mid-field ridges (`|x| ≈ 2,800`), a central
  meandering river valley (`x ≈ 0`), and three graded east-west vehicle crossing corridors
  (`y = -2,600, 0, +2,600`).
- **5 Linked Territories (8-Edge Tactical Graph):**
  - `axis_hq` (**Axis West Depot**, Axis HQ) ↔ `north_ridge`, `central_bridge`, `south_depot`
  - `north_ridge` (**North Radar Ridge**) ↔ `central_bridge`
  - `central_bridge` (**Iron Valley Bridge**) ↔ `south_depot`
  - `allies_hq` (**Allies East Airfield**, Allies HQ) ↔ `north_ridge`, `central_bridge`,
    `south_depot`
- **Opposing HQs & 128 Player Spawns:**
  - **West Plateau (Axis):** Leveled staging plateau (`x ≈ -6,000`, `z = 16`) with an `8 × 8` grid
    of 64 `team_CTF_redspawn` points, motor-pool blast walls, bunkers, and watchtowers.
  - **East Plateau (Allies):** Mirrored staging plateau (`x ≈ +6,000`, `z = 16`) with an `8 × 8`
    grid of 64 `team_CTF_bluespawn` points, blast walls, bunkers, and watchtowers.
  - Four neutral `info_player_deathmatch` spawns and an `info_player_intermission` overlook camera.
- **Vehicle Pads & Original Props:**
  - Eight `vehicle_spawn` pads: two `tank` and two `transport_truck` pads per team (`respawn_time`
    `30`), using bundled original vehicle `.glb` models.
  - Original static `.glb` props (`bunker_bastion.glb`, `sandbag_wall.glb`, `watchtower.glb`)
    assigned to 5 HLOD clusters (`0..=4`), paired with `textures/common/col_concrete` convex brush
    cover walls and bridge parapets.

## Compiling with `etgold-modkit`

`maps/iron_valley/` has no `pack.toml`: `etgold-modkit build` recognises it as a built-in
procedurally generated world (`etgold_modkit::showcase::compile_iron_valley`) and writes
`dist/mods/iron_valley.pk3` containing `maps/iron_valley.egw`, the four `tile_*.ehf` heightfields,
`scripts/iron_valley.arena`, vehicle `.glb` models, and static prop `.glb` models:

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
   `Space` / `C` for handbrake. When `pak0.pk3` is mounted on the client, vehicles upgrade to the
   stock W:ET Churchill Mk VII and Opel Blitz models while falling back cleanly to bundled `.glb`
   models otherwise.
