# Iron Valley Map Props Reference

All props authored for **Iron Valley** live under:

```text
maps/ironvalley/props/<prop_name>/
```

Their runtime VFS path inside `ironvalley.pk3` is:

- LOD0: `models/ironvalley/<prop_name>.glb`
- LOD1: `models/ironvalley/<prop_name>_lod1.glb`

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

## Match the loader and plot

Read [PropKind](../../../../crates/etgold-modkit/src/showcase/props.rs) for the
current roster. Use `stem()` for filenames and `half_footprint()` for plot
reservation in local X/Y. Check the exported bounds separately. A reservation
can be larger than the physical foundation. Preserve the entrance location,
orientation and offsets when replacing a model. If the envelope changes, update
the reservation, pad, scatter clearance and neighboring placements together.

| Asset | Placement details worth checking |
| --- | --- |
| Trees | Current stems include `tree_tall`, `tree_wide`, `tree_round`, `tree_large`, `tree_slim`. Keep crown profile and trunk contact consistent across LODs. |
| Church | Half-extents 512 × 232 u include the tower reaching local X = −508. |
| Bunker | Half-extents 212 × 272 u include the chamfered walls and rear projection. |
| Watermill | Half-extents 328 × 240 u include eaves, race and wheel pier. Keep the wheel on the river side (+X locally). |
| Watchtower | Half-extents 100 × 100 u. Exterior ladder on −Y exits through a parapet opening. Ship both LODs. |
| Hedgerow | Segments tile at 512 u along X. The gap variant needs room for the gate and a clear passage. |
| Sandbags | `stock_model()` references the stock model by VFS path. Its collision proxy lives in `showcase/stock.rs`. |

## Village Palette & Shared Original Textures

Iron Valley's villages follow concept art 01 / 09: red clay-tile roofs, cream or ochre plaster
(`textures/egypt_walls_sd/stucco02` / `stucco03`) with dark timber framing
(`textures/town_wood/wood_c01`), and stone plinths and quoins (`textures/castle_wall/castle_c17`,
rubble `textures/town_wall/town_c38a`). pak0 has no red clay tile or red brick, so
`maps/ironvalley/props/_shared/gen_textures.py` generates 100% original ones
(`_shared/textures/clay_roof_*.jpg`, `brick_red_*.jpg`). Reference them with
`make_original_material("iv_clay_roof" / "iv_brick_red", ...)`, albedo + normal on LOD0 and
albedo only on LOD1.

## Adding Brand-New Iron Valley Props

- For a regular archetype update `PropKind`, `ALL`, stem, footprint and
  applicable building/tree classification. Supply both GLBs under the stem
  directory and add a placement in compounds, scatter or the relevant layout.
  Registration loads bytes. Placement makes the model appear.
- For story dressing follow [decor.rs](../../../../crates/etgold-modkit/src/showcase/compounds/decor.rs)
  and the [interior placement rules](./buildings-and-interiors.md). Add the
  stem, dimensions, mount and a room placement. These models are optional
  and missing files are skipped. The front faces local −Y. Ceiling props
  hang down from their top attachment, other decor uses bottom center.
