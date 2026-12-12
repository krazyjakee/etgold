# Shaping terrain and dressing an ETGold world

Use the owning map's generator and palette. [World authoring](../../../../docs/modding/world-authoring.md)
defines the file formats. Dublon Island's `scripts/generate_terrain.py` illustrates a shared
height grid, constrained roads and pads, and masks derived from the finished terrain.

## Read the land at three scales

Choose a representative stretch on the main approach before covering the map. Include
a change of grade, a material boundary and a structure or outcrop. For upgrades, keep
the old and new views at the same position, heading and light.

| View | What should read | If it fails |
| --- | --- | --- |
| Overhead or distant ridge | Distinct skyline, drainage, connected route and recognizable destination | Shape asymmetrical ridge shoulders, saddles, valleys and catchments. Remove equally spaced cones, noisy horizons and circular pad halos. |
| Approach | A road cut into a bank, a crossing with supports, a field edge or a tidal shelf | Give each transition a section through the terrain. Cut the uphill side, fill the downhill side, taper to the existing slope and leave space for a ditch or retaining wall. |
| Standing height | Ground grain at human scale, believable contact, a clear path through cover | Compare against a step, tyre or doorway. Fix texture scale, base intersections, grass encroachment and repeated marks. Keep walking surfaces smooth. |

Preserve authored objectives, traversal widths, grades, clearances and sightlines.
For a new coast vary the profile with exposure. A sheltered bay can have a broad
shallow shelf and a narrow damp margin, a rocky point can drop quickly below water.
Keep drainage going downhill to a plausible outlet. Break up steep, stretched
heightfield faces with aligned rock meshes, ledges and a rubble apron at the toe.
Use a shared fracture direction and bury the bases. Keep loose fragments off routes.

## Build one continuous surface

- Work in Z-up world units. For an N by N layout of square tiles with R samples per
  side, the shared grid has `N * (R - 1) + 1` samples per side. Cell width is
  `tile_size / (R - 1)`. Row zero is minimum Y. Decode height as
  `min_z + sample / 65535 * (max_z - min_z)`. Keep height in float until 16-bit export.
- Use world coordinates and fixed seeds for variation. Solve the broad landform first,
  blend in road profiles and pad transitions, attenuate erosion near constraints and
  restore exact pad heights. A feature narrower than a few cells belongs in a mesh,
  a mask or the material. Avoid adding bump noise to the collision surface.
- Derive slope, drainage and masks across tile edges on the finished surface. Duplicate
  boundary height samples when slicing. Match **decoded** elevations and gradients on
  both sides. Sample splats in the same world space at their own resolution. Inspect
  an obliquely lit hillshade across seams, as a height ramp can hide a sharp crease.
- For precise placement on a cell, use the collision triangles from
  [heightfield.rs](../../../../crates/etgold-physics/src/egw_collision/heightfield.rs).
  Given local fractions `fx, fy` from the low XY corner and decoded heights, use
  `z00 + fx*(z10-z00) + fy*(z11-z10)` for `fx >= fy`, otherwise
  `z00 + fy*(z01-z00) + fx*(z11-z01)`. A cutout needs its own support surface.
  Sample rotated corners, entries, perimeter and interior grid points. If local
  skirt bottom is S and floor top is F, require `origin_z + S <= lowest perimeter`
  and `origin_z + F > highest interior`, with clearance. Regrade the pad, step
  the foundation or relocate it when the interval is too small. Reconnect entries.

## Paint the material distribution

1. Read each tile's `material_layers` in RGBA order (up to four). Treat all channels,
   including alpha, as linear weights. Never premultiply or discard RGB under zero
   alpha. Start with a dominant substrate. Bias exposed convex slopes toward stone,
   sheltered hollows toward soil, and wet margins toward sediment where appropriate.
   Vary thresholds over broad patches to break contour bands.
2. Use distance from the actual path for a compacted road core, ragged shoulders
   and intermittent verge. Keep junctions connected. Reserve hard edges for built
   surfaces. Hand-place distinctive scars at bends or gates where traffic explains
   them. A straight tyre track baked into a square repeat crosses unrelated roads.
3. Apply explicit overrides for pads, portals and roads after natural variation.
   Normalize nonnegative active weights per texel, with a defined base when all
   weights vanish. Inspect a false-color blend and the dominant layer against
   the road network. Maintain `surface_flags` and any `layer_surface_flags` overrides.
4. Keep masks distinct. The world `grass_mask` uses R for growth, G for verge and B
   for moisture. Stop growth on road cores, cutouts, water, floors and thresholds.
   Use `material_weights`, `edge_bias`, `moisture_bias` and slope limits per species.
   Exclude the same corridors from solid scatter using `exclusion_mask` and clearance.
   Group plants around shelter and water with openings between groups. Vary seed,
   patch size, age and outline while preserving the species' proportions. Check
   that the underlying ground still reads when grass fades.

## Choose ground textures at world scale

Set `uv_world_size` per material. Start near 2 source texels per unit (512 px over
256 u, 1024 px over 512 u), then compare feature size to nearby props. For example,
a 4 u embedded stone should span 8 px at that density. Match the physical repeat
when substituting a higher resolution version of the same artwork. The terrain
shader already varies distant tiling. Keep directional landmarks out of the tile.

For original albedo, fill in a brief like this with the actual layer and palette.

> Seamless square overhead orthographic sample of [material] covering [width in
> metres] across, flat diffuse illumination. [Dominant substrate and value range],
> [irregular embedded fragments and approximate physical size], [fine connected
> grain]. Quiet areas between clusters. Equal edge brightness, continuous relief
> across both axes. Exclude cast shadows, highlights, vignettes, horizon, large
> isolated objects and repeating stamps.

Match normal relief to actual features and roughness to the substrate. Keep soil,
wet stone and sand dielectric. Use registered linear normal and ORM maps (R AO,
G roughness, B metallic) where available. Compare a **3×3 repeat** at full size
and as a thumbnail. Repair edge seams, mirrored crosses, a single conspicuous
pebble repeated nine times, and brightness waves. Check adjacent materials together
at their intended scales, including a shallow grazing angle for stretched rock,
oversized grain and sparkling highlights.

## Dress the approach

Put the largest landmark against a quiet backdrop. At each point of interest,
choose a use that explains the smaller objects. A ferry landing might have a
worn ramp, posts following the waterline and a stack set back from the unloading
path. Let orientation, spacing, ground wear and vegetation gaps tell the same
story. Remove clutter that hides a doorway, makes a false route or repeats in
an obvious row. Check the reverse approach and the skyline after distant LODs
replace detailed models.
