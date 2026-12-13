# Large `.egw` Map Authoring & Visual QA Checklist

This document captures hard-won engineering and art-production rules for building large ETGold World (`.egw`) maps (up to `65,536 × 65,536` Quake units) so new maps pass in-engine visual and gameplay review cleanly on the first playtest.

For the core format specification, see [`world-authoring.md`](./world-authoring.md). For the prop-level Blender workflow, see [`.agents/skills/etgold-prop-pipeline/SKILL.md`](../../.agents/skills/etgold-prop-pipeline/SKILL.md).

---

## 1. Sky, Horizon Ocean & Atmosphere

- **Never inherit `textures/skies/sd_batterysky` onto sunny maps.** `sd_batterysky` is Normandy's overcast grey-slate sky. For sunny temperate, Mediterranean, desert, or South Pacific maps, author a custom sky shader (or pick a sunny blue stock skybox such as `textures/skies_sd/sd_siwasky`) and align `[world.sun]` color/elevation to match.
- **Making an island ocean stretch seamlessly to the horizon:**
  1. Keep all playable island landmass comfortably inside the `[[world.water]]` ocean plane (`mins_xy..maxs_xy`) with an open navigable sea margin on all four sides.
  2. Author `[world.skybox_3d]` (`scale = 0.0625`, `clip_far = 24000..48000`) with a wide horizon ocean ring starting **just inside** the playable water perimeter (`±(world_half * scale)`) and extending cleanly to the horizon (`radius >= 20000` in skybox units), tinted to match the exact diffuse/specular color of `[[world.water]]`.
  3. Set `[world.skybox_3d.fog]` `color` to match the **lower skybox horizon hue** (bright pale azure for tropical blue skies — never muddy grey!), and keep `near` well past the playable coastline (`>= 2400`) so the mid-ground ocean stays vivid blue-teal before blending smoothly into the horizon sky.
  4. Verify in client startup logs that the water shader resolves and renders (check for zero missing-texture warnings on `[[world.water]] shader`).

---

## 2. Terrain Materials & Biome Palette Cohesion

- **Never ship naive procedural "polka-dot pebble" ground textures.** Pure noise-plus-scattered-circles scripts create unnatural speckled/bean-like surfaces when tiled across large open terrain.
  - **Preferred:** Reuse stock/HD W:ET terrain textures by VFS path, OR generate painterly/photographic seamless `1024²` tileable albedos via `image-generator`, derive `_normal.png` + `_orm.png`, and **inspect a `3×3` tiled contact sheet** before wiring into `pack.toml`.
- **Maintain one shared Biome Color Palette per map (`maps/<map>/PALETTE.md`):**
  - Lock a unified HSV/sRGB value & hue band for all green vegetation (canopy trees, palms, ferns, undergrowth, GPU grass tinting) so every plant belongs to the same world.
  - Keep base greens grounded and slightly weathered (authentic 2003 W:ET tone) — reserve brighter/higher saturation strictly for small flower petals or intentional focal accents.

---

## 3. Multi-Tier Forest & Jungle Stratification

For dense tropical forests, distribute these example strata across `[[world.grass]]` and `[[world.scatter]]`. Adapt heights and coverage to the biome.

| Stratum | Target Height (Quake u) | Implementation | Visual Role |
| --- | ---: | --- | --- |
| Ground Carpet | `10 – 22 u` | `[[world.grass]]` (low sedge / moss) | Breaks up bare terrain dirt |
| Mid Understory | `28 – 56 u` | `[[world.grass]]` (arching sword ferns, wide `height_range`) | Knee-to-waist textured undergrowth |
| Tall Jungle Floor | `60 – 120 u` | `[[world.grass]]` + `[[world.scatter]]` (broadleaf taro, reeds, banana clumps, hibiscus) | Chest-to-head concealment & deep jungle feel |
| Mid-Story Trees | `260 – 380 u` | `[[world.scatter]]` (short palms, screwpines, saplings) | Breaks mid-altitude sightlines |
| High Canopy | `440 – 640 u` | `[[world.scatter]]` (tall palms, breadfruit, banyan) | Iconic skyline & dappled sun shadows |

Use distinct `patch_scale` (`600..1800`) and `patch_threshold` (`-0.25..+0.20`) values per layer so clearings, dense thickets, and mossy slopes alternate organically.

---

## 4. Zero Floating Meshes & Zero Buried Floors

1. Sample the final 16-bit surface with the engine's
   [triangle sampler](../../crates/etgold-bsp/src/egw/heightfield.rs)
   (`sample_heightfield_surface`, diagonal `v00 → v11`). Check cutout masks
   separately. Use the supporting floor or bridge height for objects on decks.
2. For enterable buildings, include the rotated perimeter, interior vertices,
   entries and projections. Keep the skirt bottom below the lowest perimeter
   and the walkable floor above the highest interior terrain with clearance.
   Regrade and resample if needed. Dublon's −32 u skirt and +16 to +24 u
   floor are kit-specific. Check the [entry and stair clearances](../../.agents/skills/etgold-prop-pipeline/references/buildings-and-interiors.md)
   after placement.
3. **Fixed Emplacements (`misc_mg42`):** Always set `origin.z = exact_floor_or_terrain_z + 24.0` (verified against the exact surface the gunner stands on — terrain, pillbox interior floor, or balcony deck).
4. **Sloped Terrain Props (rocks, trees, hedges):** Try `z_offset = -8..-16 u` where base geometry allows. Inspect uphill and downhill contact.

---

## 5. Zero Terrain Holes & Zero Tunnels to Nowhere (`func_terrain_cutout`)

- Determine cell spacing from `tile_size / (resolution - 1)`. A cutout stamps
  complete overlapping cells. Use the [portal layout example](../../.agents/skills/etgold-large-map-pipeline/references/tunnels-and-cutouts.md)
  to size the full seal. Check the union with world and tile masks.
- Fit the portal to the terrain transition. Cover all punched cells with an
  apron, shoulders and a cap above the highest rim vertex. Inspect the inside
  corners of every vault and doorway for sky leaks.
- Trace each route from approach through exit or sealed room. Check socket
  joins, stairs and collision, allowing for cover above the whole buried crown
  (target 160 u). Walk both directions and inspect the edges from multiple
  distances as terrain LOD changes.

---

## 6. Prop geometry and material review

Review the source, reference and preview for each prop. Use available
`validate_prop.py` diagnostics alongside visual inspection. Local validators
and playtests require an explicit request under [AGENTS.md](../../AGENTS.md).

1. **Mandatory `reference.png` turnaround:** Never skip reference generation before modeling, and visually compare `preview.png` against `reference.png` for every single prop.
2. **Zero inverted normals:** Single-sided closed shells and procedural tubes (especially curved tree trunks!) must pass positive-volume / outward-normal checks AND render cleanly with `mat.use_backface_culling = True` in Blender previews.
3. **Zero coplanar Z-fighting:** Window frames, sills, lintels, trims, and floor/wall junctions must NEVER share the exact same plane coordinate across different materials/boxes — offset proud trim `>= 1.5 u` outside walls.
4. **Zero alpha-card edge lines:** Alpha-masked foliage/leaf textures MUST export with `CLAMP_TO_EDGE` (`tex.extension = "EXTEND"` in Blender) AND maintain a `>= 2 px` transparent border on non-root edges so UV edge sampling never draws stray lines out of leaves.

---

## 7. Explore Map Mode vs. Live Server Verification

For human review or explicitly requested playtests, compare the same build in
**Explore Map** and on a **live server**. Give both client and dedicated server
isolated temporary `fs_homepath` directories. Record any checks still pending.

- In **Explore Map Mode**, ETGold renders initial-state previews of `egw_objective` (`model_built` for destructibles, `model_unbuilt` for constructibles), `egw_capture_flag` / `team_WOLF_checkpoint` initial flagpoles, `egw_carryable` items, `misc_cabinet_*` stands, and `misc_mg42` emplacements, while keeping Start-Invisible (`spawnflags & 1`) post-event `func_static` rubble hidden — matching the opening state of a real match.
- On a **live `etgold-ded` server**, test full objective destruction/construction, dynamic trigger events, watercraft/vehicle spawning and driving, forward capture flag flipping/stage-locking, and bot navigation.

### Objective and vote UI audit

The source review identified the following cases. Live verification is pending.
Compare both teams on the compass, expanded map, limbo map and nearby world
badges. The maps can show several actions together. The compass caption picks
one, giving armed sites priority and breaking ties by distance.

| Map | Problem found | Live check |
|---|---|---|
| Iron Valley | Inactive sectors and already held points could look actionable. | Compare the active front and a round with multiple open sectors. Only eligible points get capture flags. A threatened friendly sector gets a shield. Check that changing the population or HQ capture rules updates the available targets. |
| Dublon Island | A distant defender could receive a message without a pin. Locked stages and empty delivery zones competed with current tasks. | At round start, check the Oil manifold, Harbor gate and Nenengua battery from both sides. Gatehouse and Roro HQ should remain hidden until all three fall. From across the island, confirm a plant shows the site, countdown and **Defuse** for Axis or **Guard** for Allies. Check a late join, simultaneous sites, clearance, and courier pickup and return. |
| Norddal | Generic landmarks could duplicate a scripted task or reveal a later step. | Follow the ticket hall, train and orders through each transition. Compare the courier with a teammate. During the bridge countdown the priority changes to **Cancel** or **Defend**. Check the office relay and the end of the countdown. |

On each map, call a map vote during play and open limbo. Check the proposal,
timer, choices and tally, including a round with one human and bots. With a
rotation configured, check that the first ballot opens at intermission and a
repeat list leaves a manually selected stats tab open.
