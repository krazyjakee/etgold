---
name: etgold-large-map-pipeline
description: >-
  End-to-end authoring, art-direction, grounding, atmosphere, and visual QA pipeline
  for large ETGold World (.egw) maps (up to 65,536 x 65,536 Quake units). Use whenever
  creating, overhauling, or auditing a large .egw map, its terrain/splat/grass biome,
  skybox and horizon ocean/vista, tunnels and cutouts, prop/building placement, or
  Explore Map / live-server playtest readiness.
---

# ETGold Large `.egw` Map Authoring & Visual QA Pipeline

Create large-scale `.egw` maps (`pack.toml` + `4×4` heightfield tiles + TrenchBroom `.map` + custom `.glb` props/vehicles) that look cohesive, grounded, and authentic in-engine on the very first playtest.

> **Companion Reference:** [`docs/modding/large-map-qa.md`](../../../docs/modding/large-map-qa.md) and [`docs/modding/world-authoring.md`](../../../docs/modding/world-authoring.md).
> **Prop Pipeline Dependency:** Every bespoke `.glb` prop or building MUST follow [`.agents/skills/etgold-prop-pipeline/SKILL.md`](../etgold-prop-pipeline/SKILL.md) (mandatory `reference.png`, backface-culled `preview.png`, and `validate_prop.py` with **0 errors and 0 geometry/material warnings**).

---

## Hard Non-Negotiable Rules (Read Before Authoring Anything)

1. **Sky & Atmosphere Must Match the Biome:**
   - **Never copy `textures/skies/sd_batterysky`** (grey overcast Normandy sky) onto a sunny, Mediterranean, desert, or Pacific map!
   - Always choose or author a sky shader matching the target weather (`textures/skies_sd/sd_siwasky` / custom azure tropical skybox shader + matching `[world.sun]` direction/color + matching `[world.skybox_3d.fog]` horizon tint).
2. **Seamless Horizon Vistas & Infinite Island Oceans:**
   - On island/coastal maps where water must stretch to the horizon, **both** `[[world.water]]` (playable water plane) **and** `[world.skybox_3d]` (horizon ocean disc) MUST share the exact same water hue, Fresnel/sunlight response, and horizon fog fade!
   - Keep `[world.skybox_3d.fog]` `near` far enough outside the playable shoreline that the distant sea stays rich blue-teal before dissolving smoothly into the skybox horizon color (never fog the near ocean into flat grey).
   - Always verify in client startup logs that playable water renders cleanly (`water_volumes >= 1`, textured water surface shader resolved in VFS) and inspect from both sea level and high peaks (`Z > +1500 u`).
3. **Zero Crude Procedural "Polka-Dot" Terrain Textures:**
   - **Never ship naive Python/Pillow noise+dot terrain textures** (e.g. uniform orange clay with evenly scattered round pebbles).
   - Prefer stock/HD W:ET terrain textures (by VFS path) OR generate painterly/photographic seamless `1024²` tileable terrain textures via `image-generator` (with matching normal + ORM maps), and **visually inspect a `3×3` tiled preview** (`read_file`) before wiring into `pack.toml`!
4. **One Shared Biome Color Palette (`PALETTE.md` / `PALETTE.toml`):**
   - Before generating ANY terrain texture, GPU grass tint, tree, bush, or rock, define a single shared biome color palette for the map:
     - Trunk/bark value & hue band
     - Canopy/foliage olive-emerald-moss value & hue band (consistent across all trees, ferns, shrubs, and GPU grass!)
     - Accent/flower exception (only small blooms/berries may use high saturation)
     - Terrain soil/sand/rock brightness band (matching W:ET's grounded, slightly weathered value range — avoid neon greens or overly saturated orange dirt).
5. **Multi-Tier Vertical Forest & Jungle Stratification (Never Uniform Carpet):**
   - A convincing forest or jungle requires **5 distinct vertical strata**, not a single uniform height band:
     1. **Ground Carpet (`10–22 u`):** sparse moss/clover/short sedge hugging terrain
     2. **Mid Understory (`28–56 u`):** arching sword ferns & broad leaves (`patch_threshold` clustered, not uniform everywhere!)
     3. **Tall Undergrowth (`60–115 u`):** elephant-ear, wild ginger, tall reeds, banana clumps (chest-to-head-high jungle pockets!)
     4. **Mid-Story Trees (`260–380 u`):** young palms, screwpines, saplings
     5. **High Canopy (`440–640 u`):** tall coconut palms, breadfruit, banyan trees
   - Use wide `height_range` spreads (`>= 2×` min-to-max ratio) and contrasting `patch_scale` / `patch_threshold` values so walking through a forest feels varied and organic.
6. **Direct Heightfield Grounding — Zero Floating Meshes, Zero Buried Floors:**
   - **Never hardcode nominal site Z values** when placing buildings, pillboxes, MG42s, cabinets, props, or vehicles in a `.map` generator!
   - Always load the **actual 16-bit PNG heightfield tiles** and bilinearly sample `z = sample_terrain_z(x, y)` at **every entity origin and every building footprint corner**:
     - **Buildings (`enterable = true`):** Place at `z_min = min(sample_terrain_z(c) for c in 4_corners_plus_center)`. The building model MUST have a **solid foundation skirt extending down to `z <= -24..-32 u`** AND an explicit **solid interior ground floor raised `+12..+24 u` above `z = 0`** (with entry stairs/ramps). This guarantees zero floating corners on slight slopes AND guarantees terrain never pokes through the interior floor!
     - **Fixed MG42s (`misc_mg42`):** Always place at `exact_standing_floor_z + 24.0` (whether on terrain, a pillbox floor, a bridge deck, or a 2nd-floor balcony). Never guess!
     - **Props & Rocks on slopes:** Sink `z_offset = -8..-16 u` into the terrain so edges never hover.
7. **Zero Terrain Holes, Zero Coplanar Floor Z-Fighting & Zero Tunnels to Nowhere (`func_terrain_cutout` Rules):**
   - On a `64 u` heightfield grid, `func_terrain_cutout` punches EVERY `64×64 u` terrain cell touched by its AABB.
   - **Never default ceiling/lintel/roof brush bottoms to `textures/common/caulk`** — every tunnel ceiling, room roof, lintel, and overhang must have a solid visible underside texture.
   - **Cutout AABB MUST be strictly 1-cell-deep (`64..128 u`) behind the portal headwall** and strictly narrower than the sealing headwall + wing walls, with a vertical retaining headwall extending from the portal roof up to `max(terrain_z) + 32` so no vertical sky/ocean void gap can open between roof and hillside.
   - **Anti-void cutout collars & outer bunker casings MUST drop their floor top `10 u` below `floor_z`** (`z0 - 10`) whenever wrapping `8 u` GLB portal/vault floor slabs, and bare brush tunnel floors must butt-joint cleanly against portal back sockets (zero coplanar competing-texture Z-fighting!).
   - **Every tunnel must be 100% continuous end-to-end:** verify mathematically (via `python3 tools/audit_egw_map.py maps/<map>`) and by walking end-to-end in-game that every tunnel has `>= 120 u` headroom everywhere, `>= +100 u` solid terrain overburden along the entire buried length, and standalone hillside caves are embedded deep into an uphill embankment (`terrain_z(back) >= origin_z + 64`).
8. **Mandatory Analytical QA Audit (`tools/audit_egw_map.py`) & Reference-First Prop Quality:**
   - **BEFORE launching the engine or declaring any `.egw` map edit complete, run `python3 tools/audit_egw_map.py maps/<map>` and resolve ALL errors (`0 errors`)**: it automatically catches invisible `caulk` ceilings, brush-vs-brush & brush-vs-GLB coplanar Z-fighting floors, unsealed cutout collars / vertical cliff gaps, floating foliage in cutouts, unembedded roadside caves, and skybox-ocean seam overlap / `SkyOceanMaterial` activation.
   - When delegating 3D props/buildings/trees (or authoring them yourself), **NEVER skip `reference.png` or visual inspection of every `preview.png`**.
   - Every prop MUST pass `validate_prop.py` with **0 errors AND 0 geometry/material warnings** (zero inverted normals, zero coplanar Z-fighting, zero alpha-card edge bleed, valid foundation skirts on enterable buildings).

---

## Phased Large-Map Workflow

### Phase 0 — Design, Shared Biome Palette & Coordinate Contract
1. Write `maps/<map>/DESIGN_PLAN.md`, `COORDINATES.md`, and **`PALETTE.md`** (defining the exact shared sRGB/HSV ranges for sky, ocean, 4 terrain layers, GPU grass, foliage trunks/canopies, and architecture).
2. Confirm world footprint (`<= ±40,000 u` recommended), tile resolution (`257²` or `513²`), playable bounds, and horizon vista strategy (`[world.skybox_3d]`).

### Phase 1 — Terrain, Sky, Ocean & Ground-Truth Material Sign-Off (Visual Gate #1)
1. Author the seamless `N×N` 16-bit heightfield tiles, RGBA splat masks, and world `grass_mask.png`.
2. Author/select the **skybox shader** (matched to the biome — blue sky for sunny maps!), **water shader**, **`[world.skybox_3d]` horizon vista**, and **4 terrain PBR material sets** (stock/HD VFS reuse OR `image-generator` seamless `1024²` textures — visually inspect `3×3` tiled renders of all 4 ground materials before proceeding!).
3. Generate `terrain/preview_heightmap.png` and verify all flat pads, road grades, shoreline slopes, and tunnel overburden depths (`>= +160 u` above crown).

### Phase 2 — Grounded Greybox `.map` + Live-Server Playtest (Visual Gate #2)
1. Build `maps/<map>/pack.toml`, custom `.vehicle.toml` files, and `maps/<map>.map` using a **direct heightfield sampler** (`sample_terrain_z(x, y)`) for every single placement.
2. Compile with `etgold-modkit validate` + `build --loose /tmp/etgold_dev/etmain`.
3. Launch **both** `etgold-ded` + `etgold-client` (isolated `fs_homepath`) and do a rapid sky/ocean/terrain/tunnel-cutout walkthrough:
   - Confirm sky is the right color & mood.
   - Confirm ocean/vista stretches seamlessly to the horizon with no hard cutoff or grey wall.
   - Confirm **zero gaping terrain holes** around tunnel cutouts.
   - Confirm every tunnel walks cleanly from Portal A to Portal B.
   - Confirm travel times, boat/vehicle clearance, and sightlines.

### Phase 3 — Reference-First Hero Assets, Foliage & Enterable Buildings (Visual Gate #3)
1. Author foliage, fortifications, vehicles, and enterable buildings in **small, visually reviewed batches** (4–6 assets per batch) strictly following `etgold-prop-pipeline`:
   - Generate `reference.png` → inspect → build in Blender with `use_backface_culling = True` + `CLAMP_TO_EDGE` alpha cards + `>= 1.5 u` trim offsets + `-32 u` building foundation skirts + `+16 u` raised interior floors → run `validate_prop.py` (0 errors, 0 geometry/material warnings) → visually inspect `preview.png` side-by-side with `reference.png`!
2. Wire into `pack.toml` (`[[world.scatter]]` + multi-tier `[[world.grass]]`) and `maps/<map>.map` using exact heightfield corner sampling.

### Phase 4 — Mandatory In-Engine Final QA Walkthrough (Visual Gate #4)
Before declaring the map ready, complete every single item in [`docs/modding/large-map-qa.md`](../../../docs/modding/large-map-qa.md) in BOTH **Explore Map Mode** and a **live `etgold-ded` server** (isolated `fs_homepath`):
- [ ] **Sky & Horizon Ocean:** Correct sky hue; seamless sea-to-horizon transition from beach level AND highest peak.
- [ ] **Terrain Textures:** Zero polka-dot/repetitive artifacts; crisp close-up detail and clean macro blending.
- [ ] **Zero Terrain Holes:** Inspect every `func_terrain_cutout` perimeter from outside and inside.
- [ ] **Every Tunnel Walkable End-to-End:** Walk through every tunnel portal-to-portal with zero dead ends or floating floors.
- [ ] **Every Enterable Building Grounded & Solid:** Walk around the exterior (zero floating corners) and inside (solid raised floor cleanly above terrain, passable doors/stairs, zero windowsill/frame Z-fighting flicker).
- [ ] **Every Tree & Plant Clean:** Walk 360° around every tree species (zero inverted/see-through trunks, zero lines sticking out of leaves, cohesive biome color palette, varied multi-tier ground plant heights).
- [ ] **Every Turret, Prop & Vehicle Grounded:** Zero floating `misc_mg42` mounts, cabinets, crates, or vehicles.
- [ ] **Explore Map & Live Server Parity:** Initial objectives, flags, carryables, cabinets, and MG42s display properly, while post-event Start-Invisible `func_static` rubble stays hidden until triggered.
