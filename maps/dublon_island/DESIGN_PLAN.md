# Dublon Island — Technical World Architecture & Multiplayer Design Plan

This document specifies the `.egw` technical layout, geographic projection, 9-sector territory lattice, objectives, vehicles, fieldcraft sightline discipline, and engine budget for **Dublon Island**, modeled as a Pacific combined-arms sibling to [`maps/ironvalley/`](../ironvalley/README.md).

---

## 1. World Coordinate Grid, Terrain Tiles & Elevation Bands

All coordinates follow id Tech 3 right-handed **`+Z`-up** (`+X` = East, `+Y` = North, `+Z` = Up; `32` Quake units = `1.0 m`).

- **World Footprint:** `65,536 × 65,536` Quake units (`X ∈ [-32,768, +32,768]`, `Y ∈ [-32,768, +32,768]` = **2.048 km × 2.048 km**), centered on Mwanon Bay / Nemwanom (`~7.376° N, 151.886° E`).
- **Precision Safety:** Strictly inside ETGold's `±40,000` recommended `f32` precision band (`docs/modding/world-authoring.md` §3).
- **Tiled Terrain (`EHF1`):** `4 × 4` seamless heightfield tiles (`16` tiles total, `16,384 × 16,384` u per tile) at **`257 × 257` samples per tile** (`64`-unit horizontal sample spacing — identical vertex resolution to Iron Valley, well under `MAX_EGW_TILE_RESOLUTION = 1025`).
- **Height Range:** `min_z = -512.0` u (`-16 m`, deep anchorage/bay floor) to `max_z = +4,608.0` u (`+144 m`, western volcanic mountain rim).
- **Sea Level (`Z = 0.0`):** `CONTENTS_WATER` brushes covering Truk Lagoon and Mwanon Bay.

### Elevation Bands (Z-Up Quake Units)

| Band | Z Range (u) | Meters | Real-World Feature & Gameplay Role |
| --- | ---: | ---: | --- |
| Deep Anchorage & Bay Channel | `-512 .. -96` | `-16 .. -3 m` | Navigable water for `watercraft` / `amphibious` boats & swimming |
| Shallow Coral Reef Flat & Mangrove | `-96 .. -24` | `-3 .. -0.75 m` | Wadeable/amphibious crossing shelves along reefs & Mwanon Bay margins |
| Sea Level Surface | `0` | `0 m` | Lagoon water plane (`CONTENTS_WATER`) |
| Reclaimed Coral Aprons, Docks & Causeway | `+48 .. +112` | `+1.5 .. +3.5 m` | Seaplane apron, piers, fuel dock, Dublon Town waterfront, Kuchua Causeway deck |
| Lower Coastal Terraces | `+128 .. +448` | `+4 .. +14 m` | Dublon Town upper streets, Oil Tank Farm pads, Comms Center, 4th Fleet HQ plaza, Naval Hospital plateau |
| Mid-Slope Fortified Ridges | `+448 .. +1,024` | `+14 .. +32 m` | Roro IJA 52nd Div HQ, Truk Shinto Shrine terraces, Admiral's Hilltop Bunkers, 100 m Comms Tunnel hillside |
| Commanding AA High Ground | `+1,280 .. +1,728` | `+40 .. +54 m` | Nenengua Hilltop (12.7 cm Type 89 AA Battery, Rangefinder Lookout, Barracks 'Esa') |
| Western Volcanic Backdrop Rim | `+2,048 .. +4,608` | `+64 .. +144 m` | Impassable steep jungle cliffs of Mt. Tonomwan & Mt. Tonofefan forming the western boundary |

### Geographic Mapping (Macro Layout)

```text
                                 NORTH (+Y = +32,768)
               [Truk Lagoon — Northern Reef & Moen/Weno in 3D Skybox]
    ┌─────────────────────────────────────────────────────────────────────────┐
    │  MOUNT TONOFEFAN    │  [9] AXIS HQ              │ [8] NAVAL HOSPITAL    │
    │  (Impassable Steep  │  4th Fleet Command        │ Kuchua Peninsula      │
    │   Volcanic Jungle   │  Citadel & Hill Tunnels   │ 29-Bldg Complex,      │
    │   Rim — West Edge)  │           │               │ Surgical Ward &       │
    │                     │  [7] NAVY HQ HILLS        │ Shoreline Pillboxes   │
    │                     │  Causeway North Head,     │      /                │
    │                     │  Rifle Range & Plaza ─────┼─────/                 │
    │                     │      /        ║           │                       │
    │     [6] RORO IJA HQ │     /   MWANON║BAY        │  <-- Open Lagoon Bay  │
    │     52nd Div HQ &   ├────/    400m  ║ Kuchua    │      (Amphibious /    │
    │     Underground     │         Stone ║ Causeway  │       Boat Flanks)    │
    │     Bunker Network  │  (West   [DESTRUCTIBLE]   │                       │
    │          │          │  Bypass)      ║           │                       │
    │          │          │       [5] COMMS RIDGE     │                       │
    │          │          │       Comms Center, Masts │                       │
    │          │          │       & 100m Flooded ─────┼───────┐               │
    │          │          │       Tunnel              │       │               │
    │          │          │          │                │ [4] NENENGUA AA HILL  │
    │  MOUNT TONOMWAN     │  [3] DUBLON TOWN          │ 12.7cm Type 89 Guns,  │
    │  (Volcanic Rim)     │  Natsushima Streets,      │ Truk Shinto Shrine,   │
    │                     │  Kinchubu Supply & Church ├─Civil Hospital,       │
    │                     │          │                │ 7 Roadside Caves      │
    │                     │  [2] OIL TANK FARM        │                       │
    │                     │  10,000-Ton Oil Tanks,    │                       │
    │                     │  Main Fuel Dock & Depot   │  [4th Fleet Anchorage │
    │                     │          │                │   & Eten Island       │
    │                     │  [1] ALLIES HQ            │   Airfield in         │
    │                     │  Nukan Seaplane Beachhead │   3D Skybox]          │
    │                     │  Twin Ramps, Crane Pier & │                       │
    │                     │  30x30m Aircraft Cavern   │                       │
    └─────────────────────────────────────────────────────────────────────────┘
                                 SOUTH (-Y = -32,768)
```

---

## 2. Territory Lattice (9 Sectors / 13 Links)

Following Iron Valley's proven 9-sector structure—with **South ↔ North** progression across **Mwanon Bay**, dual outer tactical flanks (**Roro West Bypass** and **Nenengua AA Hill / Kuchua Hospital**), and optional small-server scaling via `min_players` (`docs/modding/world-authoring.md` §9b):

| # | `region_id` | Display Name | Capture Point(s) | Approx. Center `(X, Y, Z)` | Real Historical Basis & Compound Character | `min_players` |
| --- | --- | --- | --- | --- | --- | ---: |
| 1 | `allies_hq` | Nukan Seaplane Beachhead | HQ (Allies) | `(-5,500, -24,500, +64)` | Twin 40×50 m seaplane ramps, 60 m pier, Kokuso crane dock, assembly hangars, 30×30×7 m aircraft cavern | Always |
| 2 | `oil_depot` | Oil Tank Farm & Fuel Dock | A (`r=440`) | `(-1,500, -14,500, +192)` | Terraced 10,000-ton oil tanks (intact + bomb-buckled), Main Fuel Dock, underground diesel tunnel | Always |
| 3 | `dublon_town` | Dublon Town | A (`r=440`) | `(+3,500, -5,500, +160)` | Tight urban streets: Natsushima shops, Kinchubu supply warehouses, Catholic Church, Office Dock | Always |
| 4 | `aa_battery` | Nenengua 12.7 cm Battery | A (`r=460`) | `(+20,500, -3,500, +1,536)` | Steep Enin headland: Civil Hospital, Truk Shinto Shrine steps, 7 caves, 4 twin-12.7 cm gun pits & lookout | `20` *(optional flank)* |
| 5 | `comms_ridge` | Comms Ridge & Causeway South | A (Comms Yard) & B (Tunnel North Mouth), `r=420` | `(+2,000, +3,000, +256)` | Sino Comms Center, radio masts, **110 m flooded Communications Tunnel**, south approach to Kuchua Causeway | Always |
| 6 | `roro_army_hq` | Roro IJA 52nd Div HQ | A (`r=440`) | `(-15,500, +7,500, +640)` | NRHP-listed IJA 52nd Div HQ, General's Underground Bunker Network, Akaba Hill shrine, west bypass road | Always |
| 7 | `navy_hq_hills` | 4th Fleet HQ Bridgehead | A (`r=440`) | `(+1,500, +14,500, +224)` | North end of Kuchua Causeway, stone gate posts, guard office, flagpole plaza, rifle range, lower tunnel portal | Always |
| 8 | `naval_hospital` | 4th Fleet Naval Hospital | A (`r=460`) | `(+17,500, +20,500, +256)` | 32.4×12.6 m Surgical Ward (NIDS blueprint), ward pavilions, rock-crusher rail, church, 2 shoreline pillboxes | `20` *(optional flank)* |
| 9 | `axis_hq` | 4th Fleet Command Citadel | HQ (Axis) | `(-3,500, +24,500, +448)` | Upper 4th Fleet Naval HQ offices, Admiral's residence, hilltop air-raid tunnels, concrete bunkers, north pier | Always |

### Territory Links (13 Undirected Edges)

- **Southern Approach:** `allies_hq`–`oil_depot`, `oil_depot`–`dublon_town`, `oil_depot`–`roro_army_hq` *(jungle ridge track)*
- **Southern Flank & Center:** `dublon_town`–`aa_battery`, `dublon_town`–`comms_ridge`, `aa_battery`–`comms_ridge` *(via Shrine / Civil Hospital ridge)*
- **Mwanon Bay Crossings (3 distinct ways across!):**
  - `comms_ridge`–`navy_hq_hills` *(direct over the 400 m **Kuchua Stone Causeway** + assault footbridges/boats)*
  - `comms_ridge`–`roro_army_hq` *(through the **110 m Flooded Comms Tunnel** or coastal road)*
  - `roro_army_hq`–`navy_hq_hills` *(western bay-head road & mangrove track)*
  - `aa_battery`–`naval_hospital` *(amphibious / boat crossing across the outer mouth of Mwanon Bay — `min_players "20"`)*
- **Northern Citadel:** `navy_hq_hills`–`naval_hospital`, `navy_hq_hills`–`axis_hq`, `naval_hospital`–`axis_hq`

> **Small-Server Mode (`min_players "20"`):** Below 20 players, `aa_battery` and `naval_hospital` (and their 4 outer links) deactivate cleanly into a tight 7-region core (`allies_hq ↔ oil_depot ↔ dublon_town / roro_army_hq ↔ comms_ridge ↔ navy_hq_hills ↔ axis_hq`), preserving intense action even in 6v6–10v10 matches. At 20+ players (up to 128), both eastern peninsulas and amphibious bay raids open up completely!

---

## 3. Map Objectives (`egw_objective`)

All objectives use ETGold's scriptless `egw_objective` entity (`team "owner"`, `rebuildable "1"`):

| `objective_id` | Location | Kind | Effect | Gameplay Impact |
| --- | --- | --- | --- | --- |
| `kuchua_causeway` | Center span of 400 m Kuchua Causeway (`comms_ridge` ↔ `navy_hq_hills`) | `destructible` | `bridge` | Destroys the center reinforced-concrete span across Mwanon Bay. Armor/trucks must detour via Roro West Road or cross via amphibious vehicles; engineers can rebuild the span or erect flanking timber assault footbridges. |
| `oil_depot_pumps` | Oil Tank Farm fuel manifold (`oil_depot`) | `destructible` | `vehicle_depot` | Gates region-owned Tank + Amphibious Tractor + Bow-Turret Gunboat Carrier pads at the Oil Tank Farm & Main Fuel Dock. |
| `aa_fire_control` | Nenengua Hilltop Rangefinder & Comms Mast (`aa_battery`) | `destructible` | `radar_intel` | Grants real-time command-map `radar_intel` on enemy movements in adjacent sectors across Mwanon Bay while operational. |
| `hospital_pier_crane` | Naval Hospital Boat Pier & Supply Depot (`naval_hospital`) | `destructible` | `vehicle_depot` | Gates region-owned Bow-Turret Gunboat Carrier + 6-Man Troop Launch + Light Jeep pads on the northeast Kuchua Peninsula. |
| `bay_footbridge_w` | Narrow mangrove neck west of Kuchua Causeway | `constructible` | `bridge` | Engineer-built assault timber footbridge providing an infantry bypass when the Causeway is contested or blown. |
| `bay_footbridge_e` | Shallow coral sandbar east of Kuchua Causeway | `constructible` | `bridge` | Second engineer-built assault footbridge connecting Enin shore toward Kuchua shore. |
| `cp_dublon_town` | Municipal Office courtyard (`dublon_town`) | `constructible` | `command_post` | Unlocks sheltered forward spawns in Dublon Town. |
| `cp_comms_ridge` | Communications Bunker annex (`comms_ridge`) | `constructible` | `command_post` | Unlocks forward spawns guarding the Causeway & 100 m Tunnel. |
| `cp_roro` | IJA 52nd Div HQ courtyard (`roro_army_hq`) | `constructible` | `command_post` | Unlocks forward spawns on the western bypass ridge. |
| `cp_navy_hq` | 4th Fleet Flagpole Plaza (`navy_hq_hills`) | `constructible` | `command_post` | Unlocks northern bridgehead forward spawns. |
| `cp_hospital` | Naval Hospital Surgical Ward plaza (`naval_hospital`) | `constructible` | `command_post` | Unlocks northeast flank spawns. |

---

## 4. Vehicles, Amphibious Craft & Emplacements

Leveraging ETGold's custom data-driven vehicle system (`class = "tracked" | "wheeled" | "watercraft" | "amphibious"`):

### Vehicle & Watercraft Roster (Land, Amphibious & 3 Distinct Boat Classes)

| Vehicle | Class | Crew | Role / Allocation | Historical Inspiration & Handling |
| --- | --- | ---: | --- | --- |
| **Team Tanks (`vehicle_role "tank"`)** | `tracked` | 2–3 | 2 per HQ + 1 gated at `oil_depot` | Medium/light Pacific armor (uses ETGold `allied_tank` / `axis_tank` or custom Chi-Ha / Stuart overrides later) |
| **Transport Trucks (`vehicle_role "transport_truck"`)** | `wheeled` | 6 | 3 per HQ | Base logistics & squad transport along coastal & switchback roads |
| **Light Recon Cars (`light_car`)** | `wheeled` | 4 | 3 per HQ + 1 per non-HQ road sector | Fast 4-seat field car (`maps/ironvalley/vehicles/light_car.vehicle.toml` — directly reusable or tropical olive-drab reskin) |
| **Amphibious Assault Tractor (`amtrac_lvt`)** | `amphibious` | 6 | 2 at `allies_hq` Seaplane Ramps + 1 gated at `oil_depot` | LVT-2 / Ka-Mi amphibious tractor: climbs concrete seaplane ramps and sandy beaches, swims across Mwanon Bay at `~240 u/s`, carries 6 troops + pintle MG |
| **Motorized Dinghy (`motor_dinghy`)** | `watercraft` | **2** | 2 per HQ + 1 at `dublon_town` Office Dock + 1 at `roro_army_hq` Mangrove Shore | Fast, shallow-draft **2-man outboard skiff/dinghy** (helmsman + bow scout firing personal weapon, `~420 u/s`, `120 HP`); weaves through mangrove channels and shallow reefs for rapid covert/engineer raids |
| **6-Man Troop Launch (`troop_launch`)** | `watercraft` | **6** | 2 per HQ + 1 at `oil_depot` Main Fuel Dock + 1 gated at `naval_hospital` Pier | Unarmed **6-man open-well squad carrier** (helmsman + 5 bench seats with personal weapons over low gunwales, `~340 u/s`, `260 HP`); rapid squad ferry across Mwanon Bay when the Causeway is blown or contested |
| **6-Man Bow-Turret Gunboat Carrier (`gunboat_carrier`)** | `watercraft` | **6** | 1 per HQ + 1 gated at `oil_depot` Main Fuel Dock + 1 gated at `naval_hospital` Pier | Armored **6-man assault carrier with a front-mounted bow turret** (aft helmsman + shielded bow gunner turret firing sustained heavy MG/autocannon over `±135°` forward arc + 4 squad passengers, `~300 u/s`, `420 HP`); suppresses coastal pillboxes and escorts landings |

### Fixed MG42 / Heavy MG Emplacements (`misc_mg42`, Cap: 48)

Planned total: **36–40 emplacements** (safely under the 48-gun cap):
- **2 per HQ (4)** guarding main road exits & seaplane/north piers
- **2 per capture compound (14–16)** covering road gates, causeway abutments, and tunnel mouths
- **12–14 Coastal Pillbox & Strongpoint Nests** placed inside real historical Dublon shoreline pillboxes (Kuchua north shore, Enin reef shore, Coal Dock pillbox, Roro ridge approach, Shrine terrace, and Causeway approaches)
- **4 AA Battery Perimeter Nests** guarding the Nenengua hilltop switchback

### Strongpoints (14 Minor Fortified Positions)

Splitting every long inter-sector hop into tactical cover hops (each with concrete/sandbag parapet, optional `misc_mg42`, and region-owned health + ammo cabinets):
1. **Kokuso Coal Dock Pillbox** *(Seaplane Base → Oil Depot)*
2. **Diesel Pipeline Revetment** *(Oil Depot → Roro Track)*
3. **Kinchubu Warehouse Gate** *(Oil Depot → Dublon Town)*
4. **Chuuk Civil Hospital Courtyard** *(Dublon Town → Shrine / AA Hill)*
5. **Truk Shrine Staircase Landing** *(Enin Mid-Slope)*
6. **Seven-Caves Switchback Post** *(Nenengua AA Road)*
7. **Catholic Church Square** *(Dublon Town → Comms Ridge)*
8. **Comms South Tunnel Portal** *(100 m Tunnel South Mouth)*
9. **Comms North Tunnel Portal** *(100 m Tunnel North Mouth / Roro Junction)*
10. **Akaba Hilltop Shrine Post** *(Roro East Overlook)*
11. **Mangrove Neck Picket** *(Mwanon Bay West Crossing)*
12. **Causeway Mid-Span Pillbox** *(Kuchua Causeway Passing Bay)*
13. **4th Fleet Stone Gatehouse** *(Navy HQ Entrance)*
14. **Rock-Crusher Rail Crossing** *(Navy HQ → Naval Hospital)*

---

## 5. Jungle Fieldcraft & Sightline Discipline

Iron Valley achieves crisp FPS pacing on a huge terrain by breaking meadows into `1,500–3,000` u "rooms" with hedgerows (`median distance to hard cover <= 300 u`). Dublon Island adapts this exact discipline to a **Micronesian volcanic island**:

- **Sightline Breakers (No 1 km Sniper Slopes):**
  - **Coastal & Town Zone:** Stone retaining walls, coral-block compound walls, timber/corrugated Japanese barracks, revetted earth berms around fuel tanks, and stacked cargo/oil drums divide Dublon Town and the docks into `600–1,400` u urban pockets.
  - **Jungle Ridges & Slopes:** Dense layered tropical canopy (coconut palms, breadfruit trees, tropical banyans, pandanus clusters, dense bamboo/hibiscus/fern skirts) + dark volcanic basalt boulder outcrops + terraced hillside cuts break ridge sightlines to `1,000–2,000` u while keeping clear vehicle carriageways (`>= 288 u` wide, grade `<= 15%`).
  - **Mwanon Bay & Causeway:** The 400 m stone causeway includes **concrete parapet low walls, staggered sandbag passing bays, wrecked supply truck cover, and flanking mangrove islets** so crossing infantry are never stuck in a naked 400 m shooting gallery.
- **Playable Bounds:** `[world.bounds] mode = "both"`, `return_timeout_secs = 10.0`. The western mountain rim (`Z > 2,000 u`) naturally walls off the west; the outer lagoon waters (`~120–200 m` beyond the piers & reef edges) trigger the 10-second return-to-battlefield timer, with outer `CONTENTS_PLAYERCLIP` walls at the world edge.

---

## 6. Atmosphere, Water, Sky & 3D Skybox Vista

- **Lighting (`[world.sun]`):** Crisp late-morning tropical sun slightly east-southeast (`elevation ~56°`, azimuth `~135°`, warm sunlight `[1.0, 0.96, 0.88]`, intensity `3.3`, humid ocean-sky ambient `[0.28, 0.36, 0.44]`) — angled obliquely to the South–North battle axis so neither team stares straight into glare!
- **Aerial Perspective Haze:** Soft cyan-blue marine haze (`sv_fogDist` override compatible) fading distant volcanic ridges and Truk Lagoon islands naturally.
- **Lagoon Water:** Clear tropical blue-green surface (`Z = 0`) over painted terrain splat reef-sand/coral beds (`Z = -24..-96` u) transitioning to deep navy-blue anchorage (`Z = -256..-512` u) so reefs visually telegraph where players & amphibious craft can wade vs swim!
- **`[world.skybox_3d]` (Signature Pacific Panorama):**
  - **South (`~1 km` across the channel):** **Eten Island** — unmistakable flat concrete runway island with rock seawall and distant smoke plumes!
  - **North & West:** Volcanic silhouettes of **Moen (Weno)** and **Fefan** islands rising across Truk Lagoon, plus the towering upper summits of **Mt. Tonomwan (340 m)** and **Mt. Tonofefan (239 m)** seamlessly continuing Dublon's western rim.
  - **East (Fourth Fleet Anchorage):** Distant low-poly silhouettes of anchored/burning IJN warships & merchant transports (inspired by *Yamato*, *Musashi*, and *Fujikawa Maru*) with rising black smoke columns!

---

## 7. ETGold Engine Budget Projection

| Resource | ETGold Hard Cap | Dublon Island Projected | Margin |
| --- | ---: | ---: | --- |
| Heightfield Tiles | `256` | `16` (`4×4` @ `257²`) | 6% used |
| Static Prop Instances | `32,768` | `~18,000–24,000` (incl. tropical foliage scatter) | 55–73% used |
| Convex Collision Brushes (`col_*` + world) | `65,536` | `~28,000–38,000` | 43–58% used |
| Inline Brush Submodels (`*N`) | `1,024` | `~40–80` (tunnel doors, triggers, explosive barriers) | < 8% used |
| Territory Regions | `128` | `9` | 7% used |
| `egw_objective` Entities | `64` | `11` | 17% used |
| `misc_mg42` Emplacements | `48` | `38` | 79% used |
| `misc_cabinet_*` Entities | `128` | `40` (20 H+A pairs) | 31% used |
| Custom Vehicles | `64` | `5` (`light_car`, `amtrac_lvt`, `motor_dinghy`, `troop_launch`, `gunboat_carrier`) + built-in team tanks/trucks | 8% used |
