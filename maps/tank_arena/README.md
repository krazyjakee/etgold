# Tank Arena (`.egw` Test Map)

Original ETGold World (`.egw`) test map built to validate large-scale terrain heightfields, convex
brush collision hulls (`col_*`), static glTF 2.0 props, TrenchBroom authoring, server/client
`CollisionWorld` parity, and multi-crew vehicles (Issue #52 / #58).

All geometry, heightfield data, and props are 100% original content (no copyrighted W:ET assets).

## Layout Overview

- **World Footprint:** 1024 × 1024 m open bowl (`±16,384` id units on X and Y at 32 id units/m),
  well inside the `±40,000` recommended ETGold World precision band and `±65,536` hard bound.
- **Terrain Heightfield:** 16-bit tiled heightfield forming a shallow perimeter basin with rolling
  central dunes and gentle slopes tuned for both infantry `bg_pmove` and tracked/wheeled vehicle
  traversal.
- **Opposing Motor Pools:**
  - **West / South-West (Axis):** sheltered vehicle staging pads (`vehicle_spawn` for `tank` and
    `transport_truck`), infantry spawns (`team_CTF_redspawn`), and low concrete berms.
  - **East / North-East (Allies):** mirrored motor pool (`vehicle_spawn`, `team_CTF_bluespawn`)
    with clear sightline protection on exit.
- **Vehicle Lanes & Tactical Features:**
  - Wide north, central, and south armor lanes linking the two motor pools.
  - Hull-down ridges overlooking the central basin for tank positioning and turret-only engagements.
  - Gentle concrete/earth ramps for testing slope climb, suspension contact, and cresting physics.
  - Modular cover structures and `col_*` collision hulls (bunkers, low walls, vehicle bays, and
    `func_door` inline brush entities) for infantry cover and collision parity checks.

## Compiling with `etgold-modkit`

`etgold-modkit` compiles TrenchBroom `.map` files, 16-bit terrain heightfields, and `.glb` props
into a self-contained `.pk3` containing the `.egw` manifest and runtime assets:

1. Parse the TrenchBroom `.map` with `etgold_modkit::trenchbroom::parse_trenchbroom_map` to extract
   worldspawn metadata, `col_*` convex collision hulls, inline brush entities (`func_*`), and point
   entities (`misc_gltf_prop`, `vehicle_spawn`, spawns, territory graph).
2. Generate the decimated terrain preview mesh with
   `etgold_modkit::trenchbroom::build_terrain_preview_glb` so TrenchBroom displays the heightfield
   in 3D view while placing cover structures and props.
3. Package the compiled `.egw` world and original prop assets with `etgold-modkit`:

```bash
cargo run -p etgold-modkit -- build --out dist/ maps/tank_arena
```

`maps/tank_arena/` has no `pack.toml`: `build` recognises it as a built-in procedurally generated
world and writes `dist/tank_arena.pk3` (the `.egw` manifest, its `EHF1` heightfield,
`scripts/tank_arena.arena` for map voting, and the original tank / transport truck `.glb` models).

## Playing Tank Arena

1. Put `tank_arena.pk3` in the `etmain/` of the dedicated server's homepath and of every client
   (or let clients download it).
2. Start the dedicated server directly on `tank_arena` **or** on any Classic map with map voting
   enabled (`+set g_gametype 6` or `callvote map tank_arena` — Classic vs Native mode and the
   built-in vehicle game host are selected automatically from the loaded map):

   ```bash
   cargo run --release -p etgold-server --bin etgold-ded -- +map tank_arena
   ```

   With `tank_arena.pk3` in `etmain/`, `tank_arena` automatically appears in `etgold-ded`'s
   end-of-round Map Vote (`g_gametype 6`) and in-game **Esc -> Vote -> Map** (`callvote map
   tank_arena`), and players on `tank_arena` can `callvote map <name>` to vote back to any other
   installed map.

3. Connect with `etgold-client` (`connect 127.0.0.1`). Players alternate Axis / Allies (`team
   axis` / `team allies` switches) and spawn beside their motor pool.

In game:

- `+activate` (default `F`) boards the nearest vehicle within 220 units into its first free seat
  (shown by an on-foot boarding prompt), and exits again onto a clear spot.
- Keys `1`–`7` (or `seat <N>` in console, 1-based) switch seats directly; bare `seat` cycles to the
  next free seat.
- Drivers steer with the movement keys (`Space` or `C` engages the handbrake; tanks pivot in place,
  trucks steer with speed) and get a chase camera by default. Pressing `RMB` (`weapalt`) toggles
  First-Person Gunner Optic / cab view; the tank driver aims and fires the main cannon (`+attack`).
  The top-MG gunner and truck passengers look from their seat (`cg_thirdPerson 1` gives everyone
  the chase camera).
- When `pak0.pk3` is mounted, vehicles render using the original W:ET Churchill Mk VII (temperate
  Allies with Browning / desert Axis with MG42, animated tracks and broken wrecks) and Opel Blitz
  truck models with authentic vehicle audio, falling back to the bundled `.glb` models otherwise.
- Driver movement is client-predicted with the same `bg_vmove` and EGW collision the server runs.

## Opening the Terrain Preview in TrenchBroom

1. Copy or symlink `tools/trenchbroom/ETGold/` into your TrenchBroom `games/` configuration
   directory (e.g. `~/.TrenchBroom/games/ETGold` on Linux,
   `%APPDATA%\TrenchBroom\games\ETGold` on Windows, or
   `~/Library/Application Support/TrenchBroom/games/ETGold` on macOS).
2. Launch TrenchBroom, create or open a map using the **ETGold** game profile (Quake 3 or
   Quake 3 Valve format, `softMapBounds` set to `±65536`), and point the game path at your working
   `etmain/` directory.
3. Place a `misc_gltf_prop` entity at `(0, 0, 0)` with `model` set to the generated terrain preview
   `.glb` (e.g. `models/maps/tank_arena/terrain_preview.glb`). TrenchBroom's glTF loader renders the
   Y-up preview mesh directly in the 3D viewport so brushes, `col_*` collision hulls, and
   `vehicle_spawn` pads can be aligned to the exact heightfield contours.
4. Before final compilation, remove or flag the temporary terrain preview entity—runtime terrain is
   loaded directly from the 16-bit heightfield referenced by `worldspawn.egw_terrain`.
