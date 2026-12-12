# Wolfenstein: Enemy Territory Aesthetic & Scale Reference

Follow these proportions and visual rules so new props blend seamlessly next to
original W:ET maps (`oasis`, `goldrush`, `radar`, `fueldump`, `battery`,
`railgun`) and Iron Valley terrain.

## 1. id Tech 3 World Scale (`32` units = `1 m`)

| Gameplay Reference | id Tech 3 Units | Approximate Metric |
| :--- | :--- | :--- |
| Standing player bbox | `36 × 36 × 72` | `1.12 × 1.12 × 2.25 m` |
| Standing eye above floor | `64` | `2.00 m` |
| Crouching player height | `48` (eye `40` above floor) | `1.50 m` (`1.25 m`) |
| Step-up height (`STEPSIZE`) | `18` (use `16` for stairs) | `0.50 m` |
| Jump clearance | `~44–48` | `~1.4 m` |
| Enterable doorway | `>= 80 wide × 112 tall` | `2.5 × 3.5 m` |
| Window sill height | `~40–44` above floor | `~1.3 m` (good crouch/peek cover) |
| Standard storey height | `144–160` | `4.5–5.0 m` |
| Waist-high cover (sandbags/crates) | `40–48` | `1.25–1.50 m` |
| Ammo / supply crate | `32–64` per side | `1.0–2.0 m` |
| Fuel drum / oil barrel | `Ø 24–28 × 38–42 tall` | `0.8 × 1.25 m` |
| Transport truck clearance | `~120 wide × 144 tall` | `3.75 × 4.5 m` |
| Tank clearance | `~144 wide × 128 tall` | `4.5 × 4.0 m` |

[Movement bounds](../../../../crates/etgold-physics/src/wet_move.rs) place the
origin 24 u above the floor. Add the standing or crouched view offset (40 or
16 u) to that origin. Measure clearances against the full hull. Use the
actual vehicle definition when sizing a specific gate or turn.

## 2. Coordinate Axes & Origin

- Author in **id Tech 3 Z-up** inside Blender (`+Z` up, `+X` forward, `+Y` left).
- Place the object origin `(0, 0, 0)` on the **ground at the footprint centre**
  for freestanding props. Adapt the mount for hanging pieces and check
  [foundation depth](./buildings-and-interiors.md) against the plot.
- Standard props face `+X` forward.
- Iron Valley enterable buildings face `-Y` (front doorway on `-Y` facade, gable
  ridge along `X`) to match existing plot orientations.

## 3. Look & Feel Guidelines (2003 WWII W:ET)

- **Silhouette first:** Original W:ET props read clearly at 500–2,000 units. Use
  bold primary forms (angled corner braces, protruding timber lintels/sills,
  thick concrete plinths, recessed window bays, chamfered metal bands, pitched
  eaves) rather than tiny sub-unit micro-detail.
- **Weathered wartime palette:** Desaturated, grounded WWII European/North
  African colors — muted olive drab, feldgrau, oxidized steel, weathered pine
  and oak planks, damp limestone/sandstone, chalky stucco plaster, slate/terracotta
  roof tiles, dusty burlap canvas. Avoid pure black (`< 0.04`), pure white
  (`> 0.85`), or saturated modern paints.
- **PBR restraint:** Keep non-metals matte to satin (`roughness 0.72–0.95`,
  `metallic 0.0`). Only bare/worn steel hardware (straps, hinges, bolts, rails,
  barrels) should use `metallic 0.80–0.95` and `roughness 0.30–0.55`. Painted
  armor/wood/plaster stays dielectric (`metallic 0.0`).
- **Texel density:** Match W:ET brush/prop scale:
  - Large architectural surfaces (walls, roofs, concrete): `128` units per UV tile
    (roughly `2–4 px/unit` at `256–512` stock resolution, scaling automatically
    with the HD pack).
  - Medium/small props (crates, barrels, sandbags, furniture): `48–64` units per
    UV tile.

### Build for the viewing distance

At a 90° horizontal field of view, a 64 u wide prop 1024 u away occupies
about 60 pixels on a 1920 px frame near the center. Estimate width as
`frame_width * prop_width / (2 * distance)` for that FOV. Judge recognition
at that scale. Spend triangles on the profile, recesses, contact points and
openings. Save subpixel seams, shallow scratches and grain for the material.

| Family | Give the model a distinctive outline | Check up close |
| --- | --- | --- |
| Crates, carts and furniture | Separate the frame, infill and load. Leave visible air under raised parts. | Run braces into supports, seat hardware on a face and give lids a lip. Vary wear on grips and feet. |
| Buildings and ruins | Step the roof mass, vary bay depths and preserve open passages. | Return the jamb material into the reveal, cap exposed wall ends, show eave thickness and support projecting floors. |
| Canvas and soft goods | Vary tension between anchors. Show a weighted sag or compressed contact patch. | Radiate folds from attachment points and carry hems around corners. Avoid identical inflated lobes. |
| Rock groups | Give each a broad fracture face and subordinate broken planes. Group related sizes around a buried mass. | Align strata and let dirt collect in protected cracks. Keep exposed crests cleaner than the soil line. |
| Trees and shrubs | Taper the trunk through forks, offset branch tiers, group crowns around the branches and preserve sky gaps. | Attach leaf stems to the structure, vary card tilt and bend and inspect from beneath. Remove isolated cards, radial spokes and dense hidden layers. |

For repeated props, vary a defining feature such as crown spread, lean, load or
broken edge with a stable seed. Compare a cluster from the route. Keep bases,
sockets, collision and palette compatible across variants. Remove details that
turn into flicker or indistinct speckle in the smaller view.

## 4. Polycount & LOD Budgets

| Prop Class | LOD0 Target Tris | LOD1 Target Tris | `col_*` Hulls |
| :--- | :--- | :--- | :--- |
| Small clutter (crate, barrel, sign, post) | `80 – 450` | Optional (`40 – 150`) | `1 – 4` boxes/prisms |
| Medium cover (sandbag wall, cart, generator) | `300 – 1,200` | `100 – 350` | `2 – 8` convex pieces |
| Natural prop (tree, boulder, bush) | `250 – 1,400` | `60 – 300` | Trunk/rock hull (`0` for bushes/canopy) |
| Enterable building / bunker / tower | `1,200 – 8,000` | `250 – 1,500` (simplify interiors, retain key openings) | Convex wall/floor/stair/roof slabs (`<= 64` verts each) |

Hard engine caps (`GlbLimits::runtime_prop()`):
`<= 32 MiB` file, `<= 65,536` vertices, `<= 262,144` indices, `<= 256` primitives,
`<= 4,096` nodes, single embedded image `<= 16 MiB` and `<= 4096×4096`.

## 5. Wind Sway & Procedural Animation Convention

Static props **never** embed glTF `animations` or `skins`. Environmental motion
lives in `etgold-client`'s GPU vertex shader (`q3_foliage_sway.wgsl` +
`render/visual_lab/foliage.rs`) so thousands of instanced trees and bushes sway
at zero CPU cost with synchronized shadows and weather wind direction.

- **Opt-in only:** Set `wind_sway = true` in `prop.toml` only for trees, bushes,
  grass tufts, camouflage canopies, and banners. Rigid props omit it (`false`).
- **LOD0 movable parts only:** Bake weights via `prop_lib.apply_foliage_sway_weights`,
  `apply_canopy_sway_weights`, or `apply_sway_weights` onto the movable mesh
  (`ETGOLD_SWAY` → exported as glTF `COLOR_0`):
  - `R` = primary sway amplitude weight (`0.0` = anchored trunk/root/pole,
    `1.0` = free branch tip or hanging hem)
  - `G` = secondary flutter phase offset (`0.0..1.0`)
  - `B = 0.0`, `A = 1.0`
- **Keep trunks, poles, rocks, buildings, `col_*`, and LOD1 static** (zero
  `COLOR_0` attribute) so distant LODs/impostors stay cheap and anchored bases
  never detach from the ground.
- **Rigid mechanical motion** (e.g., rotating radar dish head): separate the
  moving assembly into a named glTF child node driven by client `Transform`
  rotation rather than vertex sway or glTF animations.
