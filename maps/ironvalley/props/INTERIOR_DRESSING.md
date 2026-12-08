# Iron Valley — Interior Dressing Prop List

Goal: make the enterable buildings feel lived-in and fought-over **without changing how
players move through them**. Today every room is a shell (plaster/stone walls, plank floor,
partitions, stairs) plus 4–8 generic pieces from `compounds/interiors.rs` (table + chairs,
beds, stove, dresser, rack, barrel). Rooms are empty because nothing is on the **walls**, the
**ceilings**, the **tabletops** or the **floor**. Those are the layers to add.

## The story

Autumn 1944. The front has rolled into the valley. The villagers of Westbrook, Kesselfeld,
Millford, Hollow Farm and Eastvale were evacuated with a day's notice: suitcases half-packed,
bread still on the table, the clock stopped. Since then both armies have moved through. Houses
are billets and platoon posts, the church is an aid station, the barns hide vehicles and ammunition,
the Rail Depot warehouse is a supply dump, and engineers have wired Millford for demolition.
Every interior should show both layers: **civilian life cut short** with **military occupation**
on top of it.

## Flow-safety rules (hard constraints)

| Layer | Collision | Placement rule |
|-------|-----------|----------------|
| **Wall-mounted** (pictures, shelves, pegs, maps, sconces) | none | Mounted at Z ≥ 48 (or ≥ 72 when depth > 8u), depth ≤ 12u, not over window/door openings |
| **Ceiling-hung** (lamps, hams, herbs, hoist chains) | none | Bottom edge Z ≥ 88 above floor (player head is 72, jump arc clears) |
| **Tabletop / on-furniture** | none | Sits on an existing table, dresser, workbench, rack or shelf top |
| **Floor scatter** (rugs, papers, straw, casings, glass) | none | ≤ 8u tall; purely visual |
| **Low floor items** (crates, sacks, boots, buckets) | solid **only** if ≤ 16u tall (stepped over, STEPSIZE 18), otherwise non-solid | Must hug a wall |
| **Wall-hugging solids** (cabinets, stacks, bunks) | solid | Depth ≤ 24u, use `against_wall` (keeps 64u door/window clearance, 72u stair clearance) |

**Never** place anything solid in: room centres (the existing table set is the only exception), window bays
(firing positions), the barn drive-through lane, the mill door lane, garage bays forward of
`Y = 100`, the church centre aisle, stair landings, or loft/gallery edges.

**No look-alikes:** do not dress with models that read as interactive. That means no stock
`radios_sd/compost*` (the command-post objective), no `mg42b.mdc` (reads as a usable MG42), no
`supplystands` (reads as a cabinet), and no `goldbox` / `cmarker_*`. Health and ammo props
must read clearly as *scenery*: closed, stacked or broken.

Source key: **S** = stock pak0 by reference · **G** = procedural box model (`Gen` in
`compounds/furniture.rs`) · **A** = authored Blender `.glb` via the prop pipeline · **P** = existing Iron Valley prop reused.

---

## Shared kit (used across many buildings — build these first)

| # | Prop | Size (u) | Layer | Src | Notes |
|---|------|----------|-------|-----|-------|
| 1 | Framed picture (portrait / landscape / religious), 3 variants | 20×2×26 | wall | G | stock painting/canvas textures; one tilted variant |
| 2 | Wall clock (stopped), pendulum case | 14×6×40 | wall | A | the "time stopped at evacuation" beat |
| 3 | Crucifix / small house shrine | 8×3×14 | wall | G | central-European Catholic villages |
| 4 | Wall shelf with jars / crockery / books, 3 fills | 48×10×24 | wall | G | mounted at Z 56–80 |
| 5 | Peg rail with coats, caps, bags | 48×10×40 | wall | A | civilian and military variants (greatcoat, helmet on peg) |
| 6 | Oil lamp, hanging, plus a table version | 10×10×24 | ceiling/top | A | optional emissive/dynamic light at night |
| 7 | Candle stub / candlestick | 3×3×8 | top | G | non-solid |
| 8 | Rag rug / runner, 3 patterns | 96×64×1 | floor | G | flat card, breaks up bare planks |
| 9 | Scattered papers, letters, photos | — | floor/top | S | `debris/personal1–5.mdc` (only `personal1` used today) |
| 10 | Broken glass + plaster chunks decal set | — | floor | G | under windows; reads as shelling |
| 11 | Spent cartridge scatter (rifle + MG belt links) | 32×32×1 | floor | G | under windows in "firing post" rooms only |
| 12 | Tableware set (plates, mugs, bread loaf, bottle) | on table | top | A | civilian meal abandoned |
| 13 | Military tabletop set (mess tins, ration tins, canteen, map, field telephone) | on table | top | A | occupation layer |
| 14 | Stahlhelm / Brodie helmet, dropped | 12×12×8 | floor/top | A | both sides' kit, matching team presence |
| 15 | Rifle rack, wall-mounted, 3 rifles | 40×10×48 | wall | A | depth 10, mount Z ≥ 24 |
| 16 | Jerry can (single + pair) | 14×7×19 | low floor | A | non-solid (19 > step) |
| 17 | Ammo box (small steel MG box) stack | 12×6×8 each | low floor | A | stack of 1–2 solid, otherwise non-solid |
| 18 | Suitcase / bundle, open and closed | 26×8×18 | low floor | A | the evacuation beat; one spilling clothes |
| 19 | Wooden bucket / milk pail | 12×12×14 | low floor | G | solid OK (14 < 18) |
| 20 | Blackout curtain, half-drawn | 48×2×64 | wall (window edge) | A | hangs *beside* the opening, never across it |
| 21 | Wall map with pins / orders sheet | 40×1×30 | wall | G | stock map textures |
| 22 | Field telephone + wire running along the skirting | 10×8×8 + wire | top/floor | A | wire is non-solid, follows baseboards to a window |
| 23 | Firewood stack by hearths | 40×16×28 | wall-hug | P | reuse `timber_log_pile` scaled, or G |

## Village house (Westbrook, Eastvale): billet / platoon post

*Ground: parlour + kitchen with stone hearth · Upper: three bedrooms off the stair landing.*

| Room | Props | Layer |
|------|-------|-------|
| Kitchen | hearth crane with cauldron + kettle; utensil rail over hearth; sink basin + water jug on dresser; coffee grinder; plate rack (wall); hanging dried sausages / onions from joists | wall/ceiling/top |
| Parlour | Volksempfänger-style table radio (generic, unbranded); armchair (wall-hug, A); framed family photos; wall clock (stopped); rug; sewing basket | wall/top/wall-hug |
| Occupation layer | wall map + field telephone on the table; rifle rack; helmets on pegs; mess tins on the table; 1–2 ammo boxes by the door wall | mixed |
| Upper bedrooms | washstand with basin + pitcher (wall-hug 16 deep); open wardrobe with clothes spilling; half-packed suitcase on the bed; chamber pot under the bed; child's wooden toy (horse / spinning top) | wall-hug/top/floor |
| "Sniper room" variant (1 upper room per site) | mattress dragged to a side wall (flat, ≤ 8u); blanket; binocular case; spent casings + glass under one window; tin of cigarettes | floor only, **nothing on the sill** |

## Cottage (single-storey, two rooms): labourer's cottage / forward aid post

| Room | Props | Layer |
|------|-------|-------|
| Hearth room | cauldron on hearth; herb bundles + garlic strings from joists; butter churn (wall-hug); clogs by the door wall; salt box (wall); bread oven peel leaning by the hearth (wall-hug, thin) | ceiling/wall/low floor |
| Back room | spinning wheel (wall corner, A); trunk at the foot of the bed; icon + candle | wall-hug |
| **Aid-post variant** (~1 in 3 cottages) | 2 stretchers leaning against the wall (A, 8u deep); stretcher on the floor with a blanket (≤ 8u, non-solid); medic satchel; bandage rolls + enamel basin on the table; red-cross armband on a peg; plasma bottle hung from a joist nail | wall-hug/floor/top/ceiling |

## Farmhouse (Kesselfeld, Hollow Farm): company HQ in a farm kitchen

*Ground: parlour, stair hall, kitchen with hearth · Upper: three front bedrooms, landing, rear room.*

| Room | Props | Layer |
|------|-------|-------|
| Kitchen | preserves shelf (jars, wall); cured ham + sausages from a ceiling rack; milk churns ×2 by the back door wall (non-solid, 28u); cheese boards on a shelf; big copper pot on the hearth; bread on the table; cellar trapdoor (flat decal, no hole) | wall/ceiling/floor |
| Parlour → **HQ room** | officer's desk against the wall (G); typewriter + stacked forms (top); filing boxes (wall-hug); 2 wall maps + range card; field telephone switchboard (wall-hug, A); wire spool, small (stock `spool_sd/spool.md3` is yard-sized, so make a small A version); officer's greatcoat + cap on the peg rail | wall/wall-hug/top |
| Stair hall | coat stand (wall-hug, corner); boots by the stair foot (≤ 8u, non-solid, **outside** the 72u stair keep-out); umbrella/walking-stick stand | wall-hug/floor |
| Upper | sewing machine on a treadle table (wall-hug); crib (wall-hug); quilt on the bed; one room as an NCO billet (kit bags along the wall, washing line strung joist-to-joist with socks/shirts at Z ≥ 90) | wall-hug/ceiling |

## Barn: vehicle hide + ammunition store (+ the farm it used to be)

*Drive-through lane |y| < 104 stays clear. Lofts at Z 120 with plank parapets.*

| Area | Props | Layer |
|------|-------|-------|
| Tack wall | harness + horse collars on pegs; coiled ropes; lantern on a hook; horseshoe nails / tools board | wall |
| Hand tools | pitchforks, rakes, scythe, flail **wall-mounted on pegs** (not leaning, so nothing pokes into the lane) | wall |
| Stalls | feed sacks (stack ≤ 16u solid, otherwise non-solid); wooden feed bin (wall-hug); spare cart wheel leaning (wall-hug, 8u deep); chicken crates (stack, wall-hug) | wall-hug/low floor |
| Military layer (stalls only) | tarp-shrouded motorcycle-with-sidecar silhouette (A, generic/unbranded) in one stall bay; stacked jerry cans; artillery shell crates (A) under a tarp; tyre pair | wall-hug inside stall bays |
| Lofts | loose hay drift (floor card); hay bales already exist; a "lookout" nest at one hayloft window: blanket + casings + binocular case, flat only | floor |
| Ceiling | rope + pulley hay hoist from the ridge beam (Z ≥ 140 bottom); swallows' nests (tiny, ambient) | ceiling |

## Warehouse (Rail Depot): Wehrmacht supply dump

*Front freight bay, side freight bay, rear-west office mezzanine with ground office below.*

| Area | Props | Layer |
|------|-------|-------|
| Freight floor (along walls and the low concrete divider only) | grain/flour sack pallets (A, wall-hug 24 deep); stencilled ammo crate stacks (vary `supply_crate`); oil drum clusters; jerry can racks (wall-hug); tyre stacks; spare tank road wheels + track links leaning (A) | wall-hug |
| Freight equipment | sack truck / hand trolley parked against a pilaster (A, thin); decimal platform scale (wall-hug, A); chain hoist hanging from a truss (ceiling, hook at Z ≥ 120) | wall-hug/ceiling |
| Ground office | desk + `chair_office3.mdc` (S, unused today); filing cabinet; wall safe; ledger + rubber stamps (top); timetable / freight board (wall); wall telephone; small iron stove with flue (wall-hug) | wall/wall-hug/top |
| Mezzanine | clerk's desk with a typewriter; parcel shelves (wall); coat rack | wall-hug/wall |
| Walls | stencilled warning signs (generic German "Rauchen verboten"-style, original art); railway lamp on a hook; loading-bay number boards | wall |
| Floor | oil stains, straw, torn sacking, scattered grain decals | floor |

## Church: aid station in the nave

*Nave with two pew blocks around a 120u centre aisle; chancel step + altar; west organ gallery at Z 136.*

| Area | Props | Layer |
|------|-------|-------|
| Altar / chancel | altar cloth + two candlesticks + missal (top); crucifix on the east wall; lectern/pulpit against the chancel wall (wall-hug); altar-rail kneeler cushions (flat) | top/wall/wall-hug |
| Walls | Stations of the Cross plaques ×6 (wall); hymn number board; memorial plaque (WWI names, nice irony); votive candle stand against a pier (wall-hug, A) | wall |
| Pews → aid station | 2–3 stretchers laid **across pew tops** (top layer, no floor intrusion); blankets on pews; medical crates at pew ends against the outer wall; enamel basins, bandage rolls, bloodied rags on pew seats; hymn books scattered | top/wall-hug |
| Font | baptismal font in the corner by the door wall (corner, wall-hug both sides; keep the 64u door clearance) | wall-hug |
| Gallery | small pipe-organ case against the west wall (wall-hug, A, depth ≤ 24); sheet music; an observer's nest at a lancet (flat blanket, binocular case) | wall-hug/floor |
| Shelling damage | fallen plaster chunks + stained-glass shard scatter under 2 lancets; dust shafts (particle, optional) | floor/vfx |

## Watermill (Millford hero): working mill, rigged for demolition

*Meal floor (ground) with pit-wheel casing, bins, sacks · Stone floor (upper) with millstone tuns, grain crates, partition.*

| Area | Props | Layer |
|------|-------|-------|
| Meal floor | sack hoist chain hanging through the upper-floor trap (ceiling, ends Z ≥ 88); flour scoops + sieves on wall pegs; grain scale (wall-hug); miller's tally board (wall); flour dust drift (floor) | ceiling/wall/floor |
| Spares | spare millstone leaning against a wall (A, 12u deep); spare wooden cog wheel (wall-hug); mill bills (dressing picks) on a rack | wall-hug/wall |
| Stone floor | miller's cot (bed already placed) + lamp; grain-crate labels; hopper funnels (exist) | top |
| **Demolition layer** (Millford bridge objective story) | engineers' explosive crates stacked at the river-side wall (wall-hug, A, clearly stencilled); detonator plunger box (top of a crate, non-solid); firing-cable reel (small A spool) with cable running along the skirting and out of the door toward the bridge | wall-hug/top/floor |

## HQ garage (motor pool, Axis and Allied HQ)

*Three bays stay 150u wide and clear forward of `Y = 100`; everything below is behind that line or on the rear wall.*

| Props | Layer |
|-------|-------|
| tyre stacks; engine block on a stand (A, rear corner); jerry can rack (wall); oil drums + hand pump; gas cylinder pair chained to the wall; battery-charger cart (wall-hug) | wall-hug |
| hand tools on the existing notice boards (wrench/spanner silhouettes); fan belts + hoses on pegs; "drive slowly" / bay number signs | wall |
| chain hoist hanging over each bay's rear (ceiling, hook Z ≥ 96); work lamp on a cord | ceiling |
| oil stains + tyre tracks (floor decal, also in front of the bays) | floor |
| side-specific: Axis vs Allied stencils, tool chest colour, helmet on the bench | top/wall |

## Bunker (pillbox: front firing room, rear ammo/rest room)

| Room | Props | Layer |
|------|-------|-------|
| Firing room | range card + sector sketch pinned under each slit (wall, *below* the slit); periscope stowage bracket (wall); MG belt boxes on the weapon shelf (top); spare barrel tube in a wall clip; flare pistol + cartridges (top); gas-mask canisters on hooks | wall/top |
| Rear room | 2 fold-up wall bunks, folded down (wall-hug, 24 deep, A); small iron stove + flue pipe to the ceiling (wall-hug); water canister; first-aid wall box; ventilation hand-crank fan (wall); pin-up / calendar (wall); playing cards + mug on a crate (top) | wall-hug/wall/top |
| Ceiling | caged bulkhead lamp; cable runs along the ceiling beams | ceiling |
| Floor | spent casings + belt links under the slits; muddy boot prints decal | floor |

## Watchtower deck + command post (small, high-visibility)

| Where | Props | Layer |
|-------|-------|-------|
| Watchtower deck | binoculars + thermos on the parapet ledge (top, non-solid); field telephone on a corner post (wall); rain cape on a nail; signal lamp in a corner (wall-hug, ≤ 16u) | top/wall |
| Command post | already dressed (radio, map board, crates). Add only: a mug, a dropped pencil, and spent cigarettes (top/floor) | top/floor |

---

## Build order (most impact for the least work)

1. **Placement modes in `interiors.rs`:** add `on_wall(z, depth)`, `from_ceiling(z_bottom)`,
   `on_top_of(Placed)` and `floor_scatter()` next to `against_wall` / `centred`. All of them are
   non-solid by construction (no `col_*` hulls), so they cannot affect movement.
2. **Shared kit #1–#13 as `Gen` box models.** Pictures, shelves, rugs, tableware and papers are
   boxes with stock textures. They fill every house, cottage and farmhouse at once.
3. **Story variants per plot:** pick *billet / aid post / HQ / sniper room / looted* from the
   existing per-plot `SplitMix64` so neighbouring houses differ, with no per-map tables
   (general rule).
4. **Authored `.glb` hero pieces (A):** wall clock, peg rail with coats, stretcher, sidecar-motorcycle
   tarp silhouette, shell crates, spare millstone, organ case, fold-up bunk, engine stand,
   explosive crates with detonator. Roughly 15 assets.
5. **Optional lighting pass:** make oil lamps, bunker bulkhead lamps and church candles small
   emissive/dynamic lights for night and dusk readability.

**Rough count:** ~25 shared props + ~45 building-specific props ≈ **70 new assets**. About 40 of
them are cheap `Gen` boxes, ~25 are authored Blender props, and ~5 reuse unused stock pak0
models (`chair_office3`, `personal2–5`, `bel_lamp_5k_gm`, `bel_lamp_arm_gm`, `sconce3`).
