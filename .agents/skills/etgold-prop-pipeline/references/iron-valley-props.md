# Iron Valley Map Props Reference

All props authored for **Iron Valley** live under:

```text
maps/iron_valley/props/<prop_name>/
```

Their runtime VFS path inside `iron_valley.pk3` is:

- LOD0: `models/iron_valley/<prop_name>.glb`
- LOD1: `models/iron_valley/<prop_name>_lod1.glb`

## Setting & Biome

Iron Valley is a `49,152 × 49,152` id-unit (~1.5 × 1.5 km) temperate Central
European river valley with rolling hills, pine/oak/birch woodland, agricultural
farms (`kesselfeld`, `hollow_farm`), stone/timber villages (`westbrook`,
`eastvale`), a river town with three concrete bridges (`millford`), a fortified
hilltop (`radar_hill`), a rail freight yard (`rail_depot`), and two fortified HQ
plateaus (`axis_hq`, `allies_hq`).

Preferred stock W:ET texture families for Iron Valley:
- Village plaster, stone, and timber: `textures/town_wall/`, `textures/town_roof/`,
  `textures/castle_wall/`, `textures/castle_wood/`, `textures/chateau/`,
  `textures/chat_wood/`, `textures/stone/`
- Bunkers, concrete, and bridges: `textures/bunker_sd/`, `textures/miltary_wall/`,
  `textures/seawall_wall/`, `textures/battery_wall/`
- Rail depot & industrial metal: `textures/factory_sd/`, `textures/metals_sd/`,
  `textures/metal_misc/`, `textures/railgun_props/`
- Military props, crates, sandbags, barrels: `textures/props/`,
  `textures/props_sd/`, `textures/awf_props/`
- Foliage & temperate wood/bark: `textures/temperate_sd/`, `textures/forest_sd/`,
  `textures/assault_rock/`

## Existing 19 Procedural Archetypes (Footprints & Conventions)

Source of truth: `crates/etgold-modkit/src/showcase/props.rs`.
When replacing one of these existing archetypes with a Blender-authored prop,
keep the **same stem, footprint, doorway placement, and orientation** so scatter
and village plot placement stay collision-free.

| Stem | Category | Half-Footprint `(X, Y)` id units | Notes / Orientation |
| :--- | :--- | :--- | :--- |
| `pine_tall` | Tree | `(64, 64)` | ~300u trunk, 5 canopy tiers, solid trunk `col_wood_*`, LOD1 |
| `pine_wide` | Tree | `(64, 64)` | ~220u trunk, 4 wide tiers, solid trunk `col_wood_*`, LOD1 |
| `oak_round` | Tree | `(64, 64)` | Broadleaf trunk + canopy, solid trunk `col_wood_*`, LOD1 |
| `oak_spread` | Tree | `(64, 64)` | Wide spreading oak, solid trunk `col_wood_*`, LOD1 |
| `birch` | Tree | `(64, 64)` | Slender pale-bark trunk + airy canopy, solid trunk, LOD1 |
| `bush_round` | Foliage | `(64, 64)` | Non-solid (`solid = false` in `prop.toml`), LOD1 |
| `bush_low` | Foliage | `(64, 64)` | Non-solid (`solid = false` in `prop.toml`), LOD1 |
| `rock_boulder` | Rock | `(96, 80)` × `64` tall | Solid convex `col_rubble_*` / `col_*` hull, LOD1 |
| `rock_slab` | Rock | `(150, 96)` × `46` tall | Low cover slab, solid convex hull, LOD1 |
| `rock_mossy` | Rock | `(112, 104)` × `72` tall | Moss-capped forest boulder, solid convex hull, LOD1 |
| `house` | Building | `(248, 200)` | 2-storey enterable village house, front door `-Y`, ridge `X`, stairs, LOD1 |
| `cottage` | Building | `(216, 184)` | 1-storey enterable cottage, front door `-Y`, ridge `X`, LOD1 |
| `farmhouse` | Building | `(312, 216)` | 2-storey farmhouse, front door `-Y`, ridge `X`, stairs, LOD1 |
| `barn` | Building | `(344, 248)` | Timber barn (`col_wood_*`), wide double-bay openings on `±X`, LOD1 |
| `warehouse` | Building | `(472, 280)` | Brick/industrial rail depot warehouse, large bays, LOD1 |
| `church` | Building | `(500, 232)` | Nave + bell tower at `-X` (`x = -496`), front entry, LOD1 |
| `bunker` | Fortification | `(208, 272)` | Concrete bunker, firing slits `-Y`, rear blast wall `+Y` (`+264`), LOD1 |
| `watchtower` | Fortification | `(96, 96)` | Raised guard platform + climbable `col_ladder_*` + hatch (no LOD1 required) |
| `watermill` | Building | `(328, 240)` | Millford hero mill: 2 storeys, front door `-Y`, ridge `X`, water wheel + mill race on local `+X` (river side), LOD1 |
| `sandbags` | Cover | `(136, 32)` | Waist-high stacked sandbag wall (~44u tall, no LOD1 required) |

## Village Palette & Shared Original Textures

Iron Valley's villages follow concept art 01 / 09: red clay-tile roofs, cream or ochre plaster
(`textures/egypt_walls_sd/stucco02` / `stucco03`) with dark timber framing
(`textures/town_wood/wood_c01`), and stone plinths and quoins (`textures/castle_wall/castle_c17`,
rubble `textures/town_wall/town_c38a`). pak0 has no red clay tile or red brick, so
`maps/iron_valley/props/_shared/gen_textures.py` generates 100% original ones
(`_shared/textures/clay_roof_*.jpg`, `brick_red_*.jpg`). Reference them with
`make_original_material("iv_clay_roof" / "iv_brick_red", ...)`, albedo + normal on LOD0 and
albedo only on LOD1.

## Adding Brand-New Iron Valley Props

New props (e.g. `ammo_crate`, `fuel_barrel`, `timber_bridge_post`, `road_sign`,
`farm_cart`, `radio_mast`, `rail_buffer`, `well_stone`, `field_tent`) go in
`maps/iron_valley/props/<prop_name>/` with their own `prop.toml`, `reference.png`,
`build.py`, `preview.png`, `<prop_name>.glb`, and optional `<prop_name>_lod1.glb`.
