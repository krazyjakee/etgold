# Dublon Island — World Coordinate Master Plan (Single Source of Truth)

> **Coordinate System:** id Tech 3 right-handed **`+Z`-up** (`+X` = East, `+Y` = North, `+Z` = Up; `32` Quake units = `1.0 m`).
> **World Footprint:** `65,536 × 65,536` u (`X ∈ [-32,768, +32,768]`, `Y ∈ [-32,768, +32,768]`).
> **360° Circumnavigable Island Design:** **ALL island landmass stays strictly inside `X ∈ [-20,500, +20,500]`, `Y ∈ [-19,500, +20,500]`**, surrounded on ALL FOUR SIDES (North, South, East, AND West!) by a **`12,000+ u` (~375 m) wide navigable ocean ring** (`Z = -256..-128` seabed under `Z = 0.0` sea level) so players see open sea on every horizon and can circumnavigate the ENTIRE island by boat or amphibious craft!
> **3D Skybox Horizon Sea:** `[world.skybox_3d]` continues the lagoon ocean smoothly to the far horizon (`~15 km`) with distant Eten Island, Moen/Fefan silhouettes, and anchored/smoking Fourth Fleet ships.
> **Terrain Grid:** `4 × 4` seamless `EHF1` heightfield tiles (`16,384 × 16,384` u per tile, `257 × 257` samples per tile, `64` u sample spacing).
> **Height Range:** `min_z = -512.0` u, `max_z = +3584.0` u (`uint16` `0` → `-512.0`, `65535` → `+3584.0`; Sea Level `Z = 0.0` ≈ `uint16(8192)`).
> **Playable Bounds:** `[world.bounds] mode = "both"`, `inset = 768.0`, `return_timeout_secs = 10.0`.

This document is the shared geometric contract between:
- **Map & Systems Authoring** (`pack.toml`, `maps/dublonisland.map`, triggers, objectives, spawns, vehicles)
- **3D Terrain & Asset Authoring** (`terrain/tile_XY_height.png`, `maps/dublonisland/splat_*.png`, `src/textures/dublonisland/*`, `src/models/dublonisland/*`, `src/models/vehicles/*`, `src/models/dublonisland/skybox_horizon.glb`)

---

## 1. Heightfield Tile Layout (`4 × 4` Tiles, `16,384` u Each)

Row `0` of each PNG maps to `origin_xy[1]` (`min_y`); row `256` maps to `origin_xy[1] + 16384` (`max_y`). Adjacent tiles MUST duplicate their shared border row/column samples identically to guarantee zero seam cracks. Every outer perimeter edge of the `65,536 × 65,536` world MUST be deep open seabed (`Z = -256..-320` u, well below `Z = 0.0` water level) so the island is completely surrounded by ocean!

| Tile Index | Filename | Splat Path | `origin_xy` (`[min_x, min_y]`) | World Feature |
| :---: | --- | --- | --- | --- |
| `0` (`00`) | `terrain/tile_00_height.png` | `maps/dublonisland/splat_0.png` | `[-32768.0, -32768.0]` | SW Open Ocean & Outer Coral Reefs |
| `1` (`10`) | `terrain/tile_10_height.png` | `maps/dublonisland/splat_1.png` | `[-16384.0, -32768.0]` | South Open Sea + **Allies HQ: Nukan Seaplane Ramps & Piers** |
| `2` (`20`) | `terrain/tile_20_height.png` | `maps/dublonisland/splat_2.png` | `[0.0, -32768.0]` | South Coral Reefs & Open Lagoon |
| `3` (`30`) | `terrain/tile_30_height.png` | `maps/dublonisland/splat_3.png` | `[16384.0, -32768.0]` | SE Open Ocean (vista toward Eten Island) |
| `4` (`01`) | `terrain/tile_01_height.png` | `maps/dublonisland/splat_4.png` | `[-32768.0, -16384.0]` | **West Open Sea** + West Basalt Coastline & SW Volcanic Foothills |
| `5` (`11`) | `terrain/tile_11_height.png` | `maps/dublonisland/splat_5.png` | `[-16384.0, -16384.0]` | **Seaplane Apron/Cavern**, **Mt. Tonomwan Peak**, **Oil Tank Farm**, Main Fuel Dock |
| `6` (`21`) | `terrain/tile_21_height.png` | `maps/dublonisland/splat_6.png` | `[0.0, -16384.0]` | **Dublon Town**, Harbor Seawall, Civil Hospital, Truk Shrine, **Nenengua AA Battery** |
| `7` (`31`) | `terrain/tile_31_height.png` | `maps/dublonisland/splat_7.png` | `[16384.0, -16384.0]` | **East Cliffs of Nenengua** dropping into **East Open Ocean** |
| `8` (`02`) | `terrain/tile_02_height.png` | `maps/dublonisland/splat_8.png` | `[-32768.0, 0.0]` | **West Open Sea** + **West Submarine Cove & Flanking Beach** (`X ≈ -18200`) |
| `9` (`12`) | `terrain/tile_12_height.png` | `maps/dublonisland/splat_9.png` | `[-16384.0, 0.0]` | **Mt. Tonofefan**, **Roro Underground HQ**, **100 m Comms Tunnel**, **Kuchua Causeway**, **4th Fleet HQ** |
| `10` (`22`) | `terrain/tile_22_height.png` | `maps/dublonisland/splat_10.png` | `[0.0, 0.0]` | **Mwanon Bay East**, Anti-Boat Boom Channel, Signal Pier, **Naval Hospital Plateau** |
| `11` (`32`) | `terrain/tile_32_height.png` | `maps/dublonisland/splat_11.png` | `[16384.0, 0.0]` | **East Open Ocean** & Kuchua East Coastline |
| `12` (`03`) | `terrain/tile_03_height.png` | `maps/dublonisland/splat_12.png` | `[-32768.0, 16384.0]` | NW Open Ocean |
| `13` (`13`) | `terrain/tile_13_height.png` | `maps/dublonisland/splat_13.png` | `[-16384.0, 16384.0]` | **Axis HQ Command Citadel** & North Coastline dropping into **North Open Sea** |
| `14` (`23`) | `terrain/tile_23_height.png` | `maps/dublonisland/splat_14.png` | `[0.0, 16384.0]` | **Naval Hospital North Slope**, **Munitions Rail Depot**, NE Pillbox & **North Open Sea** |
| `15` (`33`) | `terrain/tile_33_height.png` | `maps/dublonisland/splat_15.png` | `[16384.0, 16384.0]` | NE Open Ocean |

### 4-Channel Splat Convention (`material_layers`)
| Channel | Material Name | `surface_flags` | Target Usage |
| :---: | --- | --- | --- |
| `R` (0) | `terrain/coral_sand` | `"sand"` | Beaches, seaplane apron, shallow reef seafloors (`Z < +96`), coastal coves, town paths |
| `G` (1) | `terrain/tropical_jungle` | `"grass\|landmine"` | Hillsides, hospital lawns, ridges, palm groves |
| `B` (2) | `terrain/volcanic_basalt` | `"rock"` | Slopes `> 28°`, Mt. Tonomwan/Tonofefan volcanic peaks & coastal cliffs, tunnel faces |
| `A` (3) | `terrain/laterite_mud` | `"gravel"` | Ring road, Nenengua switchback, oil berms, Mwanon Bay mangrove mudflats |

---

## 2. Master POI, Flat-Pad & Elevation Table (Compact 360° Island Inside `±20,500`)

Terrain heightfields MUST grade smooth, flat build pads (within `±2 u` over the specified flat radius) at every POI below, and drop cleanly below sea level (`Z < -128` u) outside the island coastline (`|X| > 20,500` or `|Y| > 20,500`, plus inside Mwanon Bay!).

### Allies HQ & Southern Beachhead
| Site / Landmark | Center `(X, Y)` | Target Ground `Z` | Flat Radius (u) | Notes |
| --- | ---: | ---: | ---: | --- |
| **Seaplane Apron (Main)** | `(-8800, -16200)` | `+64` | `2800 × 1500` rect | Reclaimed flat coral apron (`X: -11600..-5800, Y: -17600..-14800`) |
| **West Seaplane Ramp** | `(-10000, -18200)` | `+56 → -96` | `1280 × 1600` | Gentle `1:10` south-facing slope into open South Sea |
| **East Seaplane Ramp** | `(-7200, -18200)` | `+56 → -96` | `1280 × 1600` | Gentle `1:10` south-facing slope into open South Sea |
| **Seaplane Central Pier** | `(-8600, -19200)` | `-160` seabed | `600 × 2000` | Brush pier deck at `Z = +64` over open sea |
| **Kokuso Crane & Coal Docks** | `(-4600, -18000)` | `-160` seabed | `1400 × 1200` | Brush docks at `Z = +64`; deep boat lane south/east & west |
| **Seaplane HQ Building** | `(-11600, -16200)` | `+64` | `512` | Concrete veranda HQ facing apron |
| **Tunnel 2: Aircraft Cavern Portal** | `(-9200, -14400)` | `+72` | `448` | Cuts N into south ridge rising to `Z = +480` at `Y = -12800` |
| **Tunnel 2: Diesel Vault Exit** | `(-7000, -13200)` | `+160` | `320` | Hillside flank exit onto Oil Depot road |

### Stage 1: Southern Perimeter (`oil_tank_inferno`, `seawall_breach`, `aa_battery_sabotage`, `flag_dublon_town`)
| Site / Landmark | Center `(X, Y)` | Target Ground `Z` | Flat Radius (u) | Notes |
| --- | ---: | ---: | ---: | --- |
| **Oil Tank Farm Plateau** | `(-6400, -9600)` | `+192` | `1600` | 3 tanks + **`[1A] oil_tank_inferno`** at `(-6000, -9600, +192)` + `cp_oil_depot` |
| **Main Fuel Dock** | `(-3600, -11000)` | `-160` seabed | `1000` | Brush dock at `Z = +64`; Stage 2 boat/amtrac/tank unlock pad |
| **Dublon Town Center (`flag_dublon_town`)** | `(+1400, -4800)` | `+96` | `2200 × 1500` | Town square, shop houses, warehouses, school, Catholic church |
| **Harbor Seawall (`[1B] seawall_breach`)** | `(+5200, -5400)` | `+64` | `512` | Gate from the town road to the cargo pier. Berth boom at Y −7000 between X 5344 and 5808, linked to the Mwanon Bay boom |
| **Anti-Boat Boom Channel (Event #2)** | `(+7800, -2800)` | `-224` seabed | `2600` wide | Deep navigable entry channel from SE Open Sea into Mwanon Bay |
| **1928 Chuuk Civil Hospital** | `(+6200, -1600)` | `+224` | `640` | Terrace beside road climbing east to Truk Shrine |
| **Truk Shinto Shrine** | `(+9200, -2800)` | `+480` | `512` | Grand stairs climbing from `(+8000, -2800, +240)` to `+480` |
| **Tunnel 5: Nenengua 7 Caves Road** | `(+11600, -2200) → (+14200, -1400)` | `+700 → +1050` | `224` road | Cut bank on N side of climbing switchback |
| **Nenengua AA Battery (`[1C] aa_battery_sabotage`)** | `(+15600, -1200)` | `+1280` | `1500` | 4 circular 12.7 cm gun pits + Fire-Control at `(+15900, -1000, +1280)`; east cliff drops into East Sea at `X > +19200` |
| **AA Cliff Landslide Chokepoint (Event #3)** | `(+13800, +400)` | `+960` | `288` | Axis upper switchback road blocked by boulders after `aa_battery_sabotage` |

### Stage 2: Mwanon Bay, 100 m Comms Tunnel, Kuchua Causeway, Roro HQ & West Coast Cove
| Site / Landmark | Center `(X, Y)` | Target Ground `Z` | Flat Radius (u) | Notes |
| --- | ---: | ---: | ---: | --- |
| **Mwanon Bay Navigable Basin** | `X ∈ [-8500, +12000], Y ∈ [+1600, +9600]` | `-256..-128` | — | Opens east into East Sea; shallow mangroves `Z = -40` on west cove `X < -6500` |
| **Comms Ridge (`flag_comms_ridge`)** | `(-1000, +800)` | `+256` | `1000` | South Causeway overlook & recapturable forward flag |
| **Tunnel 1: 100 m Comms Tunnel (South Portal)** | `(-3400, +900)` | `+128` | `288` | Cuts NW under ridge rising to `Z = +512`; bore runs to North Portal |
| **Tunnel 1: Generator Hall (`comms_sluice_valve`)** | `(-4800, +1900)` | `+56` floor | interior | Ramps connect both dry galleries at `Z = +128`. Floodwater reaches `Z = +116` (Event #4) |
| **Tunnel 1: 100 m Comms Tunnel (North Portal)** | `(-6200, +2900)` | `+128` | `288` | Exits onto Roro Coastal Road & West Mwanon Bay shore |
| **Kuchua Stone Causeway** | `X = -1600, Y = +2150..+9600` | `-192` bay floor | `336` wide | Deck at `Z = +80` with a rebuildable center span at `(-1600, +5800)` |
| **Kuchua slipways** | `X = -1928, -1272` at `Y = +4848, +6752` | `-192..+80` | `320` wide | Swimmers can climb onto each landing from either end or the bay side. The boat channel stays clear between `Y = +5600..+6000`. |
| **Bay Footbridge West (`bay_footbridge_w`)** | `(-6800, +5200)` | `-64` channel | `640` | Narrow mangrove crossing with permanent jetty heads |
| **Bay Footbridge East (`bay_footbridge_e`)** | `(+5200, +6400)` | `-64` channel | `640` | Eastern reef sandbar crossing |
| **4th Fleet Stone Gatehouse (`[2A] causeway_gatehouse`)** | `(-1600, +10400)` | `+128` | `640` | North head of Kuchua Causeway blocking armor entry to north shore |
| **Roro IJA 52nd Div HQ Courtyard (`cp_roro`)** | `(-11800, +5800)` | `+384` | `1100` | West bypass stronghold on volcanic bench |
| **Tunnel 3: Roro Underground HQ (`[2B] roro_hq_collapse`)** | `(-13400, +5600)` | `+384` floor | interior | Overburden `Z >= +768`; East/South/North portals; Event #5 cave-in |
| **West Submarine Cove & Landing Beach** | `(-17800, +4200)` | `+48 → -160` | `900` | Scenic western coral cove & dock facing Open West Sea (`X < -19500`) for 360° boat flanks! |

### Stage 3: 4th Fleet Citadel, Cipher Heist & Naval Hospital
| Site / Landmark | Center `(X, Y)` | Target Ground `Z` | Flat Radius (u) | Notes |
| --- | ---: | ---: | ---: | --- |
| **4th Fleet Naval HQ (`[3C] cipher_books`)** | `(-2000, +13200)` | `+256` | `1200` | 2-story HQ; 2× Cipher Books on 2nd floor (`Z = +400`) |
| **Mwanon Bay Signal Pier (`cipher_extraction`)** | `(+1400, +9800)` | `-160` seabed | `768` | Brush pier at `Z = +72`; accessible by foot, jeep, and all 3 boat classes |
| **4th Fleet Radio Mast (Event #6)** | `(-2150, +14200)` | `+403` | `96 × 40` | Falls south from the approach road to the north balcony rail at `(-2150, +13420, +434)` |
| **Tunnel 4: Hilltop Bunker (`[3B] citadel_bunker_collapse`)** | `(-3600, +15000)` | `+512` | interior | Connects behind HQ up to Axis Citadel; triggers cave-in + mast topple |
| **Axis HQ Command Citadel** | `(-4400, +17400)` | `+720` | `1500` | Upper fortified Axis bastion; north bluff drops cleanly into North Open Sea at `Y > +20200` |
| **Axis North Pier** | `(-4600, +12400)` | `-160` seabed | `900` | Brush pier at `Z = +64` for Axis boat spawns |
| **4th Fleet Naval Hospital (`flag_hospital`)** | `(+10400, +15200)` | `+320` | `2400 × 1800` | Kuchua plateau with 3× `ijn_hospital_ward` pavilions + Surgical Courtyard |
| **Hospital Pier** | `(+8600, +12600)` | `-160` seabed | `768` | Brush pier at `Z = +64`; boat spawns follow `flag_hospital` |
| **Hospital Munitions Rail Depot (`[3A] hospital_munitions_dump`)** | `(+13200, +16800)` | `+320` | `768` | Event #7 minecart chain runs NE to shoreline pillbox `(+15200, +17800, +96)` facing Open NE Sea |

### Central-West Volcanic Island Spine (Inside the Island, Surrounded by Sea!)
| Feature | Center `(X, Y)` | Peak `Z` | Notes |
| --- | ---: | ---: | --- |
| **Mt. Tonomwan** | `(-12800, -4400)` | `+2800` | Dramatic jungle/basalt volcanic peak inside the SW-central spine; western flank drops down to coral beaches/cliffs at `X ≈ -19500` facing Open West Sea! |
| **Mt. Tonofefan** | `(-12200, +9200)` | `+2400` | Dramatic volcanic peak behind Roro & NW Citadel; NW flank drops into Open NW Sea at `X < -19500, Y > +18500`! |

---

## 3. Target Water Volume & 3D Skybox Horizon Sea
- **Primary 360° Ocean & Mwanon Bay Water (`[[world.water]]`):** `mins_xy = [-32768.0, -32768.0]`, `maxs_xy = [32768.0, 32768.0]`, `water_z = 0.0`, `bottom_z = -512.0`.
- **3D Skybox Horizon Sea (`[world.skybox_3d]`):** `models/dublonisland/skybox_horizon.glb` (`scale = 0.0625`, `clip_far = 24000.0`) — an expansive matching turquoise-to-deep-cobalt Truk Lagoon ocean disc extending visually to the horizon on ALL 360° sides (seamless with `Z = 0` water plane, hole/drop inside playable `±32768` footprint so it never z-fights with `[[world.water]]`), plus distant low-poly silhouettes of **Eten Island Airfield** (SE), **Moen & Fefan** volcanic islands (N/W), and **anchored/burning Fourth Fleet warships**!
- **Tunnel 1 Flood Water (Dynamic Event #4)** covers X = −4928…−4672 and Y = 1056…2344. The surface starts below the floor at `Z = +52` and rises 64 u after the four-second sluice warning. The final volume spans `Z = +44…+116` and meets both ramps below the landings.
