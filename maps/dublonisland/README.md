# Dublon Island (`dublonisland`) — Large-Scale Pacific Fortress `.egw` Map Plan

> **Working Title:** Dublon Island (*Natsushima* / modern **Tonoas Island**, Truk / Chuuk Lagoon, Micronesia)
> **Target Format:** ETGold World (`.egw` + `.egwbin`), 128-player **3-Stage Dynamic Multi-Objective Assault** map (classic Wolfenstein: Enemy Territory asymmetric attack/defend progression with parallel multi-objective stages, recapturable forward flags, permanent spawn unlocks, and 7 world-changing dynamic events)
> **Recommended World Footprint:** `65,536 × 65,536` Quake units (`±32,768`, **2.048 km × 2.048 km** at 32 u/m — ~33% wider per axis than Iron Valley's `49,152` u, well inside ETGold's `±40,000` precision band)

---

## 1. Painting the Picture: Why Dublon Island?

During World War II, **Dublon Island** (Japanese wartime name *Natsushima*, "Summer Island"; modern **Tonoas**) was the heavily fortified administrative and military nerve center of **Truk Lagoon**—the Imperial Japanese Navy's "Gibraltar of the Pacific." While neighboring Moen and Eten hosted land airstrips, Dublon packed **over 1,200 military and civil structures** onto its steep volcanic slopes and reclaimed coral waterfronts:

- **Imperial Japanese Navy 4th Fleet Headquarters** (and forward shore headquarters for Admiral Yamamoto's Combined Fleet, with battleships *Yamato* and *Musashi* anchored directly offshore)
- **Imperial Japanese Army 52nd Division Headquarters** & subterranean command bunkers in the volcanic hills of Roro (listed on the U.S. National Register of Historic Places)
- **Dublon Seaplane Base (Nukan)** with twin 40×50 m concrete ramps, central 60 m pier, 10-ton Kokuso crane dock, coal dock, power plant, assembly hangars, and a **30 × 30 × 7 m reinforced concrete underground aircraft storage cavern**
- **10,000-Ton Heavy Fuel Oil Tank Farm** & **Main Fuel Dock**—massive 50 m steel oil tanks terraced into the hillside (intact and bomb-buckled after Operation Hailstone)
- **Dublon Town & Kinchubu Naval Supply Waterfront**—dense timber/corrugated shop rows, Post Office, Municipal School, 1928 Chuuk Civil Hospital, Catholic Church, Office Dock, and supply warehouses
- **Communications Center & >100 m Underground Flooded Concrete Tunnel**—a barrel-vaulted, moss-stained, ankle-deep flooded bunker piercing straight under the central ridge
- **Kuchua Stone Causeway (`クツワ橋`)**—a dramatic **400+ m stone bridge/causeway** cutting straight across mangrove-lined Mwanon Bay to join the north and south peninsulas
- **Nenengua Hilltop 12.7 cm Type 89 AA Battery & Truk Shinto Shrine**—four circular concrete gun revetments with twin-barrel 12.7 cm naval dual-purpose cannons, stereoscopic fire-control lookout, searchlight, generator house, barracks, and seven roadside hillside shelter caves
- **4th Fleet Naval Hospital (Kuchua Peninsula)**—the largest Japanese naval hospital in Micronesia (29 buildings, 5 veranda-ringed ward pavilions, narrow-gauge railway to a rock-crushing platform, air-raid bunkers, and coastal pillboxes)

### Demolition objectives

Look for a **yellow X on a dark plate** on each intact demolition target. The X
identifies the structure even before its stage unlocks. When the target goes down,
the plate disappears with it. At the two gates, look for a clear gap between the
broken piers. At the fuel farm, the marked pump house is the target. The damaged
storage tank nearby is part of the scenery.

### Crossing Mwanon Bay

Allied engineers can build any of the three crossings from either bank. Look for a timber case marked with yellow chevrons at the broken end of the span. The construction icon on the Allied command map tracks availability. Completing a span removes both cases and its construction icon. They return when the span goes down.

| Crossing | Map centre (X, Y) | Build time for one engineer | Route |
| --- | --- | ---: | --- |
| West Mangrove Footbridge | −6800, 5200 | 10 s | Western footpath through the mangroves |
| Kuchua Stone Causeway | −1600, 5800 | 15 s | Central vehicle route to the gatehouse |
| East Reef Footbridge | 5200, 6400 | 10 s | Eastern footpath across the sandbar |

The terrain generator writes both the grass mask and the scatter exclusion mask. Keep the landings, deck and approaches in `WATERFRONT_CLEAR_BOXES` when moving a crossing. Regenerate terrain before running `scripts/build_greybox_map.py` so the stairs, piers and buildings use the new elevations.

### Dublon Town shop houses

`scripts/town.py` defines the five shop locations, uses and orientations. The terrain
generator uses the same plots for roof runoff, the worn approaches and the back steps.
`shop_details` in `scripts/build_greybox_map.py` fits merchandise and frontage details to
the shared shop shell. The `shop_rooms` layouts reserve the east stair and rear passage.
When changing the model, keep the counter and shelves in both detail levels to support
the shop goods. Run the [building shade bake](../ironvalley/README.md#household-details-and-baked-shade)
after exporting the shop GLBs.

### Visual & Atmospheric Identity (2003 W:ET Pacific Palette)

Where **Iron Valley** evokes misty Central European farmland, slate roofs, stone villages, and alpine pine ridges, **Dublon Island** delivers a stark, iconic **South Pacific fortress contrast**:

- **Terrain & Shoreline:** Bright crushed white coral aprons and sandy landing beaches grading into damp rust-red volcanic laterite roads, dark wet basalt cliffs, dense emerald mangrove mudflats in Mwanon Bay, and turquoise-to-cobalt shallow coral reefs.
- **Architecture:** Monolithic board-formed weathered grey Japanese reinforced concrete (blast bunkers, vaulted tunnel portals, pillboxes, coastal gun revetments, cantilevered veranda canopies) paired with pre-war *Nanyo-cho* colonial timber/stucco structures, dark corrugated tin & clay-tile hipped roofs, riveted rusting steel blast doors, and stone shrine stairways.
- **Battlefield Scars (Post-Hailstone Atmosphere):** Scorched bomb craters along the seaplane apron, a buckled/smoking 10,000-ton oil tank venting a dark vertical plume that acts as a map-wide compass landmark, shattered coral seawalls, and distant silhouettes of **Eten Island Airfield** and burning/sunken IJN transports out in the Fourth Fleet Anchorage (`[world.skybox_3d]`).
- **Lighting & Sky:** High tropical late-morning sun (`~55–60°` elevation) casting crisp palm and concrete veranda shadows, warm sunlit limestone/coral highlights, cool cyan-teal lagoon reflections, humid azure horizon haze, and moody, high-contrast tungsten/green-moss tunnel interiors.

---

## 2. Real-World Scale vs. Tight Multiplayer FPS Scale

Real Dublon Island spans **4.68 km × 3.21 km (~8.9 km²)**, dominated on its western half by steep, largely rural volcanic slopes rising to Mount Tonomwan (305–340 m) and Mount Tonofefan (239 m). Virtually **every iconic WWII installation sits inside the Eastern Twin-Peninsula Military Core** (`~2.5 km × 2.5 km`) wrapping around Mwanon Bay.

| Metric | Real Dublon Island (Full) | Real Eastern Military Core | **Iron Valley (Reference)** | **Dublon Island Plan (Target)** |
| --- | ---: | ---: | ---: | ---: |
| World Footprint (km) | `4.68 × 3.21 km` | `~2.6 × 3.0 km` | `1.536 × 1.536 km` | **`2.048 × 2.048 km`** |
| World Footprint (Quake u) | `149,760 × 102,720 u` | `83,200 × 96,000 u` | `49,152 × 49,152 u` | **`65,536 × 65,536 u`** (`±32,768`) |
| Terrain Grid | — | — | 4×4 tiles × `12,288 u` (`193²`, 64 u step) | **4×4 tiles × `16,384 u` (`257²`, 64 u step)** |
| Active Playable Land + Bay | `~8.9 km²` | `~4.2 km²` | `~2.1 km²` | **`~2.5 km²` land + `~0.7 km²` navigable bay/reefs** |
| Building / Tunnel Scale | 1:1 | 1:1 | 1:1 (`32 u = 1 m`) | **Strict 1:1 (`32 u = 1 m`)** |
| Inter-Site Spacing | 1:1 | 600–900 m | 450–650 m | **420–680 m (~0.75× outer peninsula condensation)** |
| Max Playable Elevation | 340 m | 113 m (Nenengua) | ~75 m playable / 112 m rim | **~55 m playable (Nenengua) / 145 m western rim** |

**Why this works so well:**
1. **True 360° circumnavigable island-in-the-sea:** All island landmass fits inside `±20,500 u` surrounded on all four sides (N/S/E/W) by `12,000+ u` of navigable ocean and a 360° horizon sea in `[world.skybox_3d]`, with Mount Tonomwan and Mount Tonofefan rising as a dramatic central-west volcanic spine inside the island—so players see open sea on every horizon and can circumnavigate the entire island by boat!
2. **True 1:1 architecture & tunnels:** Every building, pier, seaplane ramp, fuel tank, gun pit, and underground tunnel uses authentic human-scale dimensions derived from real WWII blueprints and archaeological surveys.
3. **Dynamic multi-objective combined arms:** Classic W:ET stage-by-stage progression (3 parallel Stage 1 targets → 2 parallel Stage 2 bay/ridge breaches → 3 parallel Stage 3 finale targets including a 2-item Cipher Book extraction heist), recapturable forward area flags that lock permanently on stage completion, **7 dramatic world-changing events** (flooding the 100 m Communications Tunnel, collapsing underground bunkers with lethal cave-ins, toppling the 4th Fleet Radio Mast into a walkable bridge, igniting the Oil Tank Farm inferno, sinking the harbor anti-boat boom chains), **5 subterranean tunnels**, and **3 distinct `watercraft` boat classes** (2-man motorized dinghy, 6-man squad launch, and 6-man bow-turret gunboat carrier) plus amphibious tractors.

---

## 3. Planning Document Index

| Document | Purpose |
| --- | --- |
| [`DESIGN_PLAN.md`](./DESIGN_PLAN.md) | Coordinate grid, heightfield & elevation zones, **3-stage multi-objective assault campaign**, recapturable forward flags, **7 dynamic world-changing events** (flooding tunnel, bunker cave-ins, falling radio mast bridge, oil inferno, harbor boom), 3 boat classes + land/amphibious vehicles, and engine budget projection |
| [`BUILDINGS_AND_TUNNELS.md`](./BUILDINGS_AND_TUNNELS.md) | Architectural schematics, real-to-Quake dimensions, ASCII floorplans, `col_*` collision specs, and `func_terrain_cutout` tunnel blueprints for all signature buildings, docks, batteries, and underground complexes |
| [`ASSET_CATALOG.md`](./ASSET_CATALOG.md) | Complete production inventory of props, modular buildings, tunnel kit pieces, tropical foliage, terrain materials, GPU grass, vehicles/watercraft, and stock `pak0.pk3` / Iron Valley reuse |
| [`reference/SOURCES.md`](./reference/SOURCES.md) | Master index, licenses, and descriptions of all **100+ downloaded real maps, 1944–1945 US Navy aerials, satellite/topo composites, NIDS blueprints, and building/tunnel photographs** |

### Key Visual References Already Downloaded

- **Annotated Scale & GIS Site Map:** [`reference/maps/07_dublon_gis_scale_overlay.png`](./reference/maps/07_dublon_gis_scale_overlay.png)
- **Full Island Satellite & Topographic Contours:** [`04_dublon_satellite_full_z15.jpg`](./reference/maps/04_dublon_satellite_full_z15.jpg) | [`05_dublon_topo_full_z15.jpg`](./reference/maps/05_dublon_topo_full_z15.jpg)
- **1944–1945 US Navy Aerial Reconnaissance:** [`01_dublon_aerial_c1945.jpg`](./reference/aerials/01_dublon_aerial_c1945.jpg) | [`02_dublon_japanese_base_feb1944.jpg`](./reference/aerials/02_dublon_japanese_base_feb1944.jpg) | [`03_dublon_seaplane_base_feb1944.jpg`](./reference/aerials/03_dublon_seaplane_base_feb1944.jpg)
- **Original 1940s Japanese Naval Hospital Ward Blueprint:** [`13_naval_hospital_surgical_ward_blueprint_2.jpg`](./reference/buildings/13_naval_hospital_surgical_ward_blueprint_2.jpg)
- **Signature Real Locations:** [Kuchua Causeway](./reference/buildings/08_kuchua_stone_causeway_1.jpg) | [100m Flooded Comms Tunnel](./reference/buildings/39_comms_100m_underground_tunnel_2.jpg) | [Aircraft Storage Cavern Portal](./reference/buildings/25_seaplane_underground_aircraft_bunker_1.jpg) | [Twin 12.7 cm Type 89 AA Gun](./reference/buildings/36_127mm_type89_aa_gun_1.jpg) | [Seaplane HQ Concrete Veranda](./reference/buildings/19_seaplane_base_hq_comms_1.jpg) | [1928 Chuuk Civil Hospital](./reference/buildings/37_chuuk_civil_hospital_1928_1.jpg) | [10,000-Ton Fuel Tank](./reference/buildings/01_ww2_japanese_fuel_tank_natsushima.jpg)
