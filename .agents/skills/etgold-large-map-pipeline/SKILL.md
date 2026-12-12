---
name: etgold-large-map-pipeline
description: >-
  End-to-end authoring, art-direction, grounding, atmosphere, and visual QA pipeline
  for large ETGold World (.egw) maps (up to 65,536 x 65,536 Quake units). Use whenever
  creating, repairing, or auditing a large .egw map, its landforms, terrain
  materials, splats, grass, foliage, set dressing, spawn and traversal routes,
  skybox and horizon ocean/vista, tunnels and cutouts, prop/building placement, or
  Explore Map / live-server playtest readiness.
---

# ETGold Large `.egw` Map Authoring & Visual QA Pipeline

Create large-scale `.egw` maps with a recognizable skyline, readable routes and convincing ground detail at player height.

> **Companion Reference:** [`docs/modding/large-map-qa.md`](../../../docs/modding/large-map-qa.md) and [`docs/modding/world-authoring.md`](../../../docs/modding/world-authoring.md).

## Find the source of the map

- **Community pack** — start from [Reference Outpost](../../../maps/reference_outpost/README.md)
  or `etgold-modkit init-world`. Follow `trenchbroom_map` in `[world]`, the heightmap
  or tile definitions, and the VFS assets under `src/`. Reuse stock assets by
  path only. Keep the map stem consistent across the manifest, entities and assets.
- **Dublon Island** — edit the [generators](../../../maps/dublonisland/scripts/)
  before their outputs. For terrain changes regenerate heights, splats and masks
  with `generate_terrain.py` before `build_greybox_map.py` reads them. Review the
  generated diff for unrelated changes. Preserve any hand edits in the generator.
- **Iron Valley** — edit [showcase.rs](../../../crates/etgold-modkit/src/showcase.rs)
  and its terrain, compounds, scatter or objective modules, plus the map's
  `grass.toml` and props as applicable. This built-in map has no `pack.toml`.

For bespoke meshes follow the [prop pipeline](../etgold-prop-pipeline/SKILL.md).
For terrain, vegetation and placement work, follow [Terrain and dressing](./references/terrain-and-dressing.md).
Use the relevant phases for the requested scope. For a fidelity upgrade, compare the same
approach before and after, preserving gameplay and the map's authored setting. Start with
one representative area and resolve visible defects there before spreading a recipe across the map.

The review criteria below describe readiness. Follow repository policy for execution.
Leave audits, validators and local playtests to CI or human review unless explicitly
requested. Use an isolated temporary `fs_homepath` for authorized runs. Report which
views were inspected, what changed and which checks remain pending.

---

## Environment and placement

### Sky, water and horizon

- Match the sky shader to the weather. Avoid the grey `sd_batterysky` on
  sunny maps. Align `[world.sun]`, shadow direction and horizon tint. Check
  for glare from both main approaches, as in Iron Valley's sun fix (`7ebb31a8`).
- For an uninterrupted ocean, match the playable `[[world.water]]` and
  `[world.skybox_3d]` sea color, reflections and fog transition. Start vista
  fog beyond the playable shore. Name the horizon GLB material with `ocean`,
  `sea` or `water` to activate `SkyOceanMaterial`. Convert the inner edge to
  world units (divide by scale for a centered, aligned vista). Overlap playable
  water by more than 256 u on every side. Leave turning room inside the bounds.
- Auto command maps shade submerged terrain using `CONTENTS_WATER`
  (`67c8fc63`). Check volume bounds and water level if a bay appears dry.
  The miniature vista cannot supply playable water. In available startup logs
  check for water volumes and missing shaders. Review from beach and summit.

### Materials and vegetation

- Define shared hue and brightness ranges for soil, sand, rock, bark, canopy,
  undergrowth and grass in the map palette. Reserve vivid colors for accents.
  Compare sunlit and shaded examples before changing a whole biome's tint.
- Use stock/HD by VFS path or original tileable albedo (typically `1024²`)
  with matching material maps. Set `uv_world_size` from real feature scale.
  Iron Valley uses 256 u repeats for 512 px textures and 224 u for gravel
  (`53ee31b0`). Inspect a `3×3` repeat at full resolution and reduced size.
  Reject evenly scattered pebble dots, conspicuous stamps and edge seams.
- Distribute vegetation by species and site. For dense tropical forest, use
  the [five height bands](../../../docs/modding/large-map-qa.md#3-multi-tier-forest--jungle-stratification)
  from 10–22 u ground cover through 440–640 u canopy. Vary `height_range`,
  `patch_scale` and `patch_threshold` by species. Keep clearings along routes.
- Key grass `material_weights` by terrain material name. For scatter,
  check `splat_channel` against each tile's RGBA order. A missing grass
  texture skips that layer (`8fd97027`). Check VFS resolution, mask
  orientation and material weights before raising density. Keep important
  cover visible on lower graphics tiers with `gameplay_occluder`.

### Ground contact and openings

- Sample every support point on the final quantized surface. Follow
  [sample_heightfield_surface](../../../crates/etgold-bsp/src/egw/heightfield.rs)
  and the [triangle calculation](./references/terrain-and-dressing.md).
  Dublon's `load_heightfield_sampler` still interpolates bilinearly. It can
  disagree with collision on uneven cells. Check cutouts separately.
- For buildings blend the pad, lock the full rotated footprint, then measure
  both extremes including protrusions, thresholds, aprons and interior grid
  vertices. Preserve floor clearance above the high point and bury the skirt at
  the low point. Regrade if both constraints cannot be met. Iron Valley's
  [5×5 plot sampling](../../../crates/etgold-modkit/src/showcase/terrain/synthesis.rs)
  and `min(hi, lo + 12)` suit its prepared plots (`565c8c0a`). Dublon's
  raised floors and deeper skirts allow seating at the footprint maximum
  when the skirt reaches the lowest edge.
- Use the actual floor or deck for indoor and elevated entities. Preserve
  each entity's origin offset, e.g. `misc_mg42` at standing floor Z + 24 u.
  Seat rigid props on their feet. For rocks and trunks start with
  `z_offset = -8..-16 u` where base geometry allows.
- Follow [Tunnels and cutouts](./references/tunnels-and-cutouts.md) before
  changing a portal, gallery or adjacent terrain. Share snapped cell bounds
  across generators. Enclose the entire opening, join floors at sockets,
  texture visible ceilings and inspect near and distant LODs.

## Routes, objectives and spawns

- Sketch a route from each initial and forward spawn to the next active objective.
  Repeat for each bridge, door, construction and capture state. Check target names,
  prerequisites, ownership, spawn activation and optional `min_players` restrictions.
  Ensure closing one route leaves the intended alternative reachable.
- Spread spawn groups. Check each player hull and the first steps out against
  final walls, furnishings, scatter and objective collision. Protect spawn exits
  when adding palisades or cover (`d7c679f8`).
- Follow the full vehicle width through turns, gates, bridge ends and pickup
  bays. Keep a reachable approach around retaining walls. Provide graded bank
  exits wherever swimmers can get trapped. Check both directions and approaches
  on foot as well as by vehicle (`f066880d`, `a813df8b`).
- Review available bake diagnostics for off-mesh link truncation. Iron Valley
  lost stairs and ledge connections in the last rows despite a successful bake
  (`7ab25bb7`). Include distant sectors, ladders and bridge detours in route review.

## Phased Large-Map Workflow

### Phase 0 — Design, Shared Biome Palette & Coordinate Contract
1. For new maps write `maps/<map>/DESIGN_PLAN.md`, `COORDINATES.md`, and **`PALETTE.md`** (defining the exact shared sRGB/HSV ranges for sky, ocean, active terrain layers, GPU grass, foliage trunks/canopies, and architecture).
2. Confirm world footprint (`<= ±40,000 u` recommended), tile resolution and cell spacing, playable bounds, and horizon vista strategy (`[world.skybox_3d]`).

### Phase 1 — Terrain, Sky, Ocean & Ground-Truth Material Sign-Off (Visual Gate #1)
1. Author the seamless `N×N` 16-bit heightfield tiles, RGBA splat masks, and world `grass_mask.png`.
2. Match sky, sun, fog, water and horizon to the palette. Inspect each active terrain layer and its transitions. Review a hillshade, a false-color splat composite and the grass/scatter exclusions together. Follow a route across tile boundaries to catch seams, disconnected roads and abrupt pad edges.
3. Generate `terrain/preview_heightmap.png` and verify all flat pads, road grades, shoreline slopes, and tunnel overburden depths (`>= +160 u` above crown).

### Phase 2 — Grounded Greybox `.map` + Live-Server Playtest (Visual Gate #2)
1. Lay out the routes, spawns and interactive entities in the map's source.
   Resolve ground contact and traversal before adding dense vegetation or dressing.
2. For **explicitly requested** checks, select the applicable tools.
   - `python3 tools/audit_egw_map.py maps/<map>` inspects pack maps with
     TrenchBroom sources. Its terrain checks assume explicit PNG tiles and
     use bilinear estimates. Review reported coordinates against the actual
     triangles. Resolve errors and review warnings. Check for floor grazing,
     coplanar brush/GLB faces, exposed undersides, missing collars, sky leaks,
     floating foliage and ocean seams. A clean audit cannot establish walkability
     or complete seals.
   - `etgold-modkit validate maps/<map>` covers pack references and budgets.
     It requires `pack.toml`. For Iron Valley use the built-in build path.
   - For a requested loose build of either kind, set `tmp` to a fresh temporary
     directory and use
     `etgold-modkit build --loose "$tmp/etmain" maps/<map>`.
     Keep the manifest, `.egwbin`, tiles, masks, models and navigation
     data from one build together. If client and server differ, compare the
     mounted map revision and referenced pak checksums first (`7ebb31a8`).
3. For a requested live playtest, launch **both** `etgold-ded` + `etgold-client` (isolated `fs_homepath`) and do a rapid sky/ocean/terrain/tunnel-cutout walkthrough:
   - Prioritize travel times, boat/vehicle clearance, sightlines and the opening
     state of each route. Use the applicable items from Phase 4.

### Phase 3 — Reference-First Hero Assets, Foliage & Enterable Buildings (Visual Gate #3)
1. Author static meshes in small, visually reviewed batches (typically 4–6)
   following the [prop pipeline](../etgold-prop-pipeline/SKILL.md). For vehicles
   follow the map's vehicle definitions and the world authoring guide.
   Compare each prop's `reference.png`, backface-culled `preview.png` and distant
   silhouette. Inspect a group in context for repeated outlines, palette drift
   and mismatched texture scale before reusing it widely.
2. Connect models and LODs in the owning generator or pack (instances, `[[world.scatter]]`, `[[world.grass]]` and the selected `.map`) using actual support heights. Keep route and sightline exclusions consistent across all layers.

### Phase 4 — Playtest readiness

Use the [QA checklist](../../../docs/modding/large-map-qa.md) for human review
or an explicitly requested playtest. Distinguish source review, inspected
previews, Explore Map results and live-server observations. Leave unobserved
items pending. Spectator noclip can hide broken collision.

- [ ] **Sky & Horizon Ocean:** Correct sky hue; seamless sea-to-horizon transition from beach level AND highest peak.
- [ ] **Terrain Textures:** Inspect from standing height, the approach and an overlook. Look for tiling, slope stretch, floating debris, misplaced vegetation, abrupt LOD changes and visible tile seams.
- [ ] **Zero Terrain Holes:** Inspect every `func_terrain_cutout` perimeter from outside and inside.
- [ ] **Every Tunnel Walkable End-to-End:** Walk through every tunnel portal-to-portal with zero dead ends or floating floors.
- [ ] **Every Enterable Building Grounded & Solid:** Walk around the exterior (zero floating corners) and inside (solid raised floor cleanly above terrain, passable doors/stairs, zero windowsill/frame Z-fighting flicker).
- [ ] **Every Tree & Plant Clean:** Walk 360° around every tree species (zero inverted/see-through trunks, zero lines sticking out of leaves, cohesive biome color palette, varied multi-tier ground plant heights).
- [ ] **Every Turret, Prop & Vehicle Grounded:** Zero floating `misc_mg42` mounts, cabinets, crates, or vehicles.
- [ ] **Explore Map & Live Server Parity:** Initial objectives, flags, carryables, cabinets, and MG42s display properly, while post-event Start-Invisible `func_static` rubble stays hidden until triggered.
- [ ] Compare the initial state in Explore Map with the same live build. On the
  server, progress the objective chain through completion and reset. Check
  changing models, collision, forward spawns, owner-gated pads and bot routes.
