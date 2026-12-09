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

Avoid flat, knee-high uniform grass carpets by authoring **at least 4–5 distinct vertical vegetation strata** across `[[world.grass]]` and `[[world.scatter]]`:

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

1. **Always sample the real 16-bit PNG heightfield tiles directly (`sample_terrain_z(x, y)`)** in map-placement scripts — never hardcode nominal elevation constants!
2. **Enterable Buildings (`enterable = true` in `prop.toml`):**
   - Place the building origin at `z = min(sample_terrain_z(corner) for corner in footprint_corners_and_center)`.
   - Every enterable building `.glb` MUST include:
     - A **solid foundation skirt** descending to **`z = -24..-32 u`** so minor terrain slopes never expose floating undersides.
     - An explicit **solid interior ground floor slab** raised **`+12..+24 u`** above `z = 0` (with walkable exterior entry steps/ramps) so the terrain mesh NEVER pokes through the interior floor.
3. **Fixed Emplacements (`misc_mg42`):** Always set `origin.z = exact_floor_or_terrain_z + 24.0` (verified against the exact surface the gunner stands on — terrain, pillbox interior floor, or balcony deck).
4. **Sloped Terrain Props (rocks, trees, hedges):** Use `z_offset = -8..-16 u` in `[[world.scatter]]` and manual placements.

---

## 5. Zero Terrain Holes & Zero Tunnels to Nowhere (`func_terrain_cutout`)

`etgold-modkit` punches every `64 × 64 u` heightfield cell overlapped by a `func_terrain_cutout` brush AABB.

- **Keep every cutout strictly INSIDE its sealing portal collar:** Size the cutout AABB to the tunnel mouth opening (typically `128 × 128 u` max on a medium portal, `256 × 128 u` on a large cavern portal), positioned slightly *behind* the portal headwall so the headwall & wing walls overlap the uncut terrain perimeter by at least `64 u` on left, right, and top.
- **Never place an orphaned cutout:** Every `func_terrain_cutout` MUST have a visible portal `.glb` or brush frame covering it AND a continuous tunnel tube connecting cleanly to an exit or sealed interior room.
- **Verify end-to-end continuity:** Walk every tunnel portal-to-portal in-game; verify zero holes into the void, zero interior brush Z-fighting, and `>= +160 u` terrain overburden above the buried crown.

---

## 6. Prop Geometry & Material Quality Gates (Enforced by `validate_prop.py`)

Before any prop enters a map, `validate_prop.py` and visual inspection of `reference.png` + `preview.png` MUST confirm:

1. **Mandatory `reference.png` turnaround:** Never skip reference generation before modeling, and visually compare `preview.png` against `reference.png` for every single prop.
2. **Zero inverted normals:** Single-sided closed shells and procedural tubes (especially curved tree trunks!) must pass positive-volume / outward-normal checks AND render cleanly with `mat.use_backface_culling = True` in Blender previews.
3. **Zero coplanar Z-fighting:** Window frames, sills, lintels, trims, and floor/wall junctions must NEVER share the exact same plane coordinate across different materials/boxes — offset proud trim `>= 1.5 u` outside walls.
4. **Zero alpha-card edge lines:** Alpha-masked foliage/leaf textures MUST export with `CLAMP_TO_EDGE` (`tex.extension = "EXTEND"` in Blender) AND maintain a `>= 2 px` transparent border on non-root edges so UV edge sampling never draws stray lines out of leaves.

---

## 7. Explore Map Mode vs. Live Server Verification

Always inspect a new map in **both** offline **Explore Map Mode** (`etgold-client --map <map>`) and a **live `etgold-ded` server** (using an isolated `/tmp` `fs_homepath`):

- In **Explore Map Mode**, ETGold renders initial-state previews of `egw_objective` (`model_built` for destructibles, `model_unbuilt` for constructibles), `egw_capture_flag` / `team_WOLF_checkpoint` initial flagpoles, `egw_carryable` items, `misc_cabinet_*` stands, and `misc_mg42` emplacements, while keeping Start-Invisible (`spawnflags & 1`) post-event `func_static` rubble hidden — matching the opening state of a real match.
- On a **live `etgold-ded` server**, test full objective destruction/construction, dynamic trigger events, watercraft/vehicle spawning and driving, forward capture flag flipping/stage-locking, and bot navigation.
