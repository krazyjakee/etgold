# Dublon Island prop material review

15 December 2026 · Source and local pack inspection · [Asset catalog](ASSET_CATALOG.md)

The logs, bags, huts and banana plants use the same models in both inspected
packs. Repacking alone will leave those surfaces unchanged. The burnt truck
differs between packs, so check the mounted archive before changing its model.

## First inspection pass

These are prop origins in map coordinates. Allow space for the camera and
compare close views with the view just beyond each model's distance switch.

| X Y Z | What to inspect | Switch distance in map units |
| --- | --- | --- |
| `-12300 6050 383.01` | Log ends, the nearby sandbag wall and supply sacks | 1,792 for the pile and wall |
| `-912.09 -6659.61 83.25` | Thatched hut walls, floor and roof | 3,072 |
| `5440 -5512 68` | Sentry box timber siding | 2,048 |
| `-8094.17 -14063.39 92.95` | Truck roof, wheels and grille | 3,072 |

## Shared surfaces

Four materials appear on 11 models across **130 distinct direct placements**.
Dugouts and meeting houses use several of these materials, so the counts
overlap. Inspect each use before changing a shared texture.

| Material | Placements | Models |
| --- | ---: | --- |
| `dublon_palm_log` | 52 | 13 piles, 22 barricades, 9 bunkers, 4 dugouts, 2 meeting houses, 2 canoes |
| `dublon_burlap` | 56 | 46 walls, 6 half rings, 4 dugouts |
| `dublon_woven_mat` | 28 | 16 huts, 2 meeting houses, 9 drying trays, 1 barrel stack |
| `dublon_thatch` | 18 | 16 huts, 2 meeting houses |

### Logs and sandbags

The [dressing builder](props/dressing/build_dressing.py) gives each pile 15
eight-sided logs. Box projection puts the same crosshatched pattern on the
sides and cut faces. Wrap the sides cylindrically, vary the starting offset
between logs and give the cut faces separate fibrous end grain. Keep the
retaining posts separate.

The [generated burlap](props/dressing/textures/make_dressing_textures.py)
repeats every 40 map units. Its fine weave fades with distance. Rotated ring
bags use simple boxes even up close and distant bags lose the bevels. Add
larger folds, seams and dirt where bags touch. Compare the wall and ring
against the supply sacks below, which use a different material.

### Surfaces assigned unrelated materials

Change individual slots in the [interior](props/interiors/build_interiors.py)
and [dressing](props/dressing/build_dressing.py) builders. Preserve the original
materials on walls and shutters.

| Surface | Placements | Assigned | Suggested replacement |
| --- | ---: | --- | --- |
| Supply sacks on stacks and handcarts | 19 stacks, 17 carts | `stucco02` | Coarse woven sacks |
| Hospital bedding | 4 beds | Plaster and shutter textures | Cotton ticking and folded cloth |
| Medical screens | 10 | `stucco01` | Light fabric |
| Bunk mattresses | 9 beds | Brown shutters | Canvas ticking |
| Map table charts | 6 tables | `stucco02` | Printed paper |

### Plant shading

The banana texture has fine veins. The near mesh has 512 live leaf panels,
each with a constant normal. Adjacent panels have different normals along the
same edge. This could explain the broad bands visible in the screenshot.
Try smoothing along the blade while retaining the central rib in the
[foliage builder](props/foliage/build_foliage.py). Compare the eight near
segments with the four distant segments at 2,048 units. Check palm fronds
that use the same builder.

Banana clumps come from the `jungle_understory_cover` scatter layer. Inspect
the separate `tropical_sword_fern` and `jungle_broadleaf_undergrowth` layers in
[pack.toml](pack.toml) for painted texture detail and root-to-tip tint.

### Hut identification

The screenshot does not establish which hut was reported. The thatched huts
and meeting houses repeat a regular 72-unit weave and four straight courses
of roofing. Check wall and floor scale separately and align the thatch from
ridge to eave. For the eight timber sentry boxes, inspect `wood_c01` and
`wood_m13`. A global edit to `wood_m13` could affect 339 direct placements.

## Burnt truck and pack versions

Commit `42b056a6` replaced both detail levels at the existing
`truck_wreck_burnt` paths used by all 15 placements. The screenshot matches
the older roofless model with a loose hub. Look for six wheels, a torn roof
and a detailed grille on the replacement.

Both local archives were named `dublonisland_v1.pk3`. The following sizes
are uncompressed GLB bytes from the review snapshot.

| Local archive | Near | Far |
| --- | ---: | ---: |
| December 14 distribution pack | 60,932 | 31,904 |
| December 15 playtest pack and replacement source | 375,884 | 216,608 |

Confirm which archive the client mounts and use the same build on the server.
The archive comparison cannot identify the pack active in the screenshot.

## Scope

The inventory covered 153 base models, 152 distance variants and 715 direct
placements across 104 models in [the map](maps/dublonisland.map). Counts
exclude procedural scatter, alternate states, runtime spawns and distance
variants. All 42 stock texture paths had matching names in the installed base
packs. Visual inspection covered selected textures. The active material
resolution, lighting and appearance in game remain unverified.
