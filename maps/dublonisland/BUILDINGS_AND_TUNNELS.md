# Dublon Island — Signature Buildings, Schematics & Subterranean Tunnel Specifications

All dimensions use ETGold's native id Tech 3 scale (**`32` Quake units = `1.0 m`**, standing player = `72 u` tall × `36 × 36 u` wide, minimum enterable doorway = `80 × 112 u`, walkable stair riser `<= 16 u`). Every structure below is grounded directly in the real WWII installations, 1940s Japanese NIDS blueprints, U.S. Navy 1944–1945 aerial reconnaissance, and University of Guam / NPS field surveys stored under [`reference/`](./reference/SOURCES.md).

---

## Part A: Subterranean Tunnels & Underground Bunkers (`func_terrain_cutout`)

ETGold natively supports true underground interiors carved through heightfield terrain using:
- **`func_terrain_cutout`** brush volumes at every tunnel portal to punch clean `ECM1` holes through the `EHF1` heightfield mesh.
- **Modular vaulted concrete tunnel `.glb` or TrenchBroom brushwork** sealed cleanly past the cutout perimeter so terrain seams are never visible.
- **`func_portal_area`** volumes at tunnel portals and interior bends to occlude exterior vistas and optimize draw calls.
- **`func_interior_probe`** volumes inside tunnels and caverns to bake moody subterranean ambient lighting distinct from tropical sunlight.

### Tunnel 1: The 100 m+ Flooded Communications Tunnel (`comms_ridge` ↔ `roro_army_hq`)
- **Real Site:** Japanese Communications Centre Underground Bunker (GPS `7.37735, 151.88477`, StoryMap #87).
- **References:** [`39_comms_100m_underground_tunnel_1.jpg`](./reference/buildings/39_comms_100m_underground_tunnel_1.jpg) · [`_2.jpg`](./reference/buildings/39_comms_100m_underground_tunnel_2.jpg) · [`_3.jpg`](./reference/buildings/39_comms_100m_underground_tunnel_3.jpg) · [`_4.jpg`](./reference/buildings/39_comms_100m_underground_tunnel_4.jpg)
- **Real Dimensions → ETGold Units:**
  - Length: **~110 m** → **`3,520 u`** main bore (+ two dogleg side galleries)
  - Clear Width: **4.2 m** → **`136 u`** (wide enough for 3 abreast, blocks tanks/trucks)
  - Crown Height: **3.35 m** → **`108 u`** (raised slightly to **`128 u`** clear inside ETGold for comfortable jumping & grenade arcs!)
  - Floor Water: Starts at **~0.25–0.35 m** (`8–12 u` ankle-deep `CONTENTS_WATER` layer), **dynamically floodable to `+74 u` (chest/neck-deep!)** via **Dynamic Event #4 (`comms_sluice_valve`)**: blowing the tidal sluice wall in the central Generator Hall triggers a 4-second klaxon warning, sweeps MG campers with a surge `trigger_hurt`, smoothly raises a full-length `func_door` `CONTENTS_WATER` plane by `+64 u`, and shorts lower tunnel lights into emergency red!
- **Architectural Detail:** Board-formed concrete barrel vault with ribbed expansion joints every `128 u`, lime/emerald tropical algae streaks near portals, square recessed concrete wall pilasters, corroded steel cable trays, rusted generator plinths + **tidal drainage sluice gate** in the central chamber, and staggered concrete blast baffle walls (`96 u` overlap) inside both portals to stop exterior tank HE splash!

```text
  [SOUTH PORTAL: Comms Ridge / Dublon Town]
          │  (Blast Baffle + Steel Door)
          ▼
     ╔═══════╗
     ║       ╠═══[Side Chamber A: Radio Switchboard Room (256x192u)]
     ║ 136u  ║
     ║ Wide  ║   <-- Shallow 10u Flooded Concrete Floor (splash footsteps)
     ║ Barrel║
     ║ Vault ╠═══[Central Generator Hall (384x256u) + Exhaust Vent Shaft]
     ║       ║        (Overhead skylight grate / ladder escape hatch!)
     ║       ╠═══[Side Chamber B: Battery / Munitions Alcove (192x160u)]
     ╚═══════╝
          │  (Blast Baffle + Sandbag Pillbox)
          ▼
  [NORTH PORTAL: Roro Coastal Road / Mwanon Bay West]
```

---

### Tunnel 2: Seaplane Base Underground Aircraft Storage Cavern (`allies_hq`)
- **Real Site:** Large Reinforced Concrete Aircraft Storage Bunker carved into the hill behind Nukan Seaplane Base (GPS `7.366067, 151.877008`, StoryMap #56).
- **References:** [`25_seaplane_underground_aircraft_bunker_1.jpg`](./reference/buildings/25_seaplane_underground_aircraft_bunker_1.jpg) · [`_2.jpg`](./reference/buildings/25_seaplane_underground_aircraft_bunker_2.jpg) · [`_3.jpg`](./reference/buildings/25_seaplane_underground_aircraft_bunker_3.jpg) · [`_4.jpg`](./reference/buildings/25_seaplane_underground_aircraft_bunker_4.jpg)
- **Real Dimensions → ETGold Units:**
  - Main Cavern: **30 m × 30 m × 7 m high** → **`960 × 960 × 224 u`**
  - Entry Portal: Massive semicircular board-formed concrete arch (`320 u` wide × `208 u` tall) with giant double-leaf riveted steel blast doors swung open (`col_metal_*`), concrete sill, and twin drainage grates!
  - Connected Rear Passage: Linked by a `128 u`-wide service drift to the **Underground Aviation Fuel Tanks Chamber** (`26_seaplane_underground_fuel_tanks.jpg`, two 650-gal steel tanks on concrete cradles) with a secondary flank exit onto the coastal hillside!
- **Gameplay Role:** Bomb-proof **Allies HQ spawn hall & forward vehicle/supply staging vault** (analogous to Iron Valley's `hq_garage` bays, immune to spawn-camping!).

```text
           [Rear Escape Exit → Hillside Track]
                         ▲
                         │ (128u Concrete Drift)
                 ┌───────┴───────┐
                 │ Underground   │  2x Cylindrical Steel Fuel Tanks
                 │ Diesel Vault  │  (384 x 256 x 144u)
                 └───────┬───────┘
                         │
       ╔═════════════════╧═════════════════╗
       ║   AIRCRAFT STORAGE CAVERN         ║  Workbenches, spare floatplane
       ║   960 x 960 x 224 u (30x30x7 m)   ║  pontoons, HQ spawn bays,
       ║   Vaulted Concrete Ribs           ║  Health & Ammo cabinets
       ╚══════════════╗   ╔════════════════╝
                      ║   ║  Giant Riveted Steel Blast Doors
             [SEMI-CIRCULAR CONCRETE ARCH PORTAL → Seaplane Apron]
```

---

### Tunnel 3: Roro IJA 52nd Division Underground HQ Complex (`roro_army_hq`)
- **Real Site:** NRHP-listed Japanese Army Headquarters Underground Bunker (`Ref #76002208`, GPS `7.37879, 151.87716`, StoryMap #5–6).
- **References:** [`06_ija_52nd_div_hq_1.jpg`](./reference/buildings/06_ija_52nd_div_hq_1.jpg) · [`07_ija_hq_underground_bunker.jpg`](./reference/buildings/07_ija_hq_underground_bunker.jpg)
- **Schematic & Dimensions:**
  - **U-shaped multi-portal hillside drift network** (`~1,800 u` total corridor length, `112 u` wide × `112 u` high rough-hewn volcanic basalt rock with timber shoring frames & poured concrete command bays).
  - **3 Portals:** East portal (facing Mwanon Bay & Akaba Hill), South portal (facing the Oil Depot jungle trail), and North portal (exiting behind the IJA HQ courtyard).
  - **Interior Rooms:** Operations War Room (map table, chalkboards, lantern/bulb lighting), Print Shop / Comms Alcove, Clinic Alcove, and Ammo Magazine.
- **Gameplay Role & Dynamic Cave-In Event #5 (`roro_hq_collapse`):** Classic multi-exit Pacific cave fortress—lets infantry flank right underneath armor holding the Roro bypass road. In **Stage 2**, Allied engineers plant dynamite on the central concrete support pillars inside the subterranean War Room: after a **5-second seismic rumble siren**, an instant-kill `trigger_hurt` (`dmg 999`) crushes everyone still trapped inside while `func_static` basalt boulder and concrete ceiling slabs permanently collapse the chamber, sealing Axis's tunnel flank and opening a blasted hillside crater path above it!

---

### Tunnel 4: 4th Fleet Naval HQ Hilltop Air-Raid Tunnels (`axis_hq` ↔ `navy_hq_hills`)
- **Real Site:** Two reinforced concrete air-raid bunkers/tunnels on the hill above Admiral Yamamoto's / Vice Admiral Hara's 4th Fleet Naval HQ (GPS `7.38285, 151.88483`, StoryMap #15).
- **References:** [`11_navy_hq_hilltop_bunkers_1.jpg`](./reference/buildings/11_navy_hq_hilltop_bunkers_1.jpg) · [`_2.jpg`](./reference/buildings/11_navy_hq_hilltop_bunkers_2.jpg) · [`_3.jpg`](./reference/buildings/11_navy_hq_hilltop_bunkers_3.jpg)
- **Schematic & Dimensions:**
  - Twin arched concrete portals (`96 × 112 u`) entering the steep bluff behind the 4th Fleet HQ plaza, linked internally by an L-shaped reinforced concrete gallery (`1,100 u` total length) with a stairway emerging inside the upper **Axis HQ Command Citadel**!
- **Gameplay Role & Dynamic Event #6 (`citadel_bunker_collapse`):** Sheltered Axis HQ egress + **Stage 3 Final Objective**. Destroying the subterranean command chamber collapses the bunker roof (lethal `trigger_hurt` + `func_static` rubble collapse) and triggers the giant **4th Fleet Steel Radio Mast** (`func_door_rotating`, `85°` pitch) to topple across the courtyard onto the upper **4th Fleet Naval HQ** balcony—forging a brand-new walkable steel truss ramp straight into the 2nd-floor **Cipher Books** room!

---

### Tunnel 5: Nenengua Road Seven Shelter Caves (`aa_battery`)
- **Real Site:** Seven small caves excavated into the volcanic cliff wall along the Japanese road ascending Nenengua Hilltop to the 12.7 cm AA Battery (GPS `7.375461, 151.893849`, StoryMap #77).
- **References:** [`33_nenengua_road_seven_caves_1.jpg`](./reference/buildings/33_nenengua_road_seven_caves_1.jpg) · [`_2.jpg`](./reference/buildings/33_nenengua_road_seven_caves_2.jpg)
- **Schematic & Dimensions:**
  - Seven shallow cliff-cut rock alcoves (`96–128 u` wide × `160–240 u` deep × `112 u` high) spaced every `240–320 u` along the inner cut bank of the switchback road—with Caves #3 and #5 internally connected by a tight `80 u`-wide bypass tunnel cutting inside the hairpin bend!
- **Gameplay Role:** Gives assaulting infantry climbing Nenengua Hill artillery-proof stepping-stone cover and a hidden shortcut across the hairpin switchback.

---

## Part B: Signature Historical Buildings & Schematics (Strict 1:1 Scale)

### 1. 4th Fleet Naval Hospital — Internal Medicine / Surgical Ward Pavilion (`naval_hospital`)
- **Real Source:** **Original 1940s Japanese NIDS Architectural Blueprint (`病院内科病舎ノ図`)** downloaded directly at [`13_naval_hospital_surgical_ward_blueprint_2.jpg`](./reference/buildings/13_naval_hospital_surgical_ward_blueprint_2.jpg) (plus site photos `12_4th_fleet_naval_hospital_1..3` & `13_*_1/3`).
- **Exact Blueprint Dimensions → Quake Units:**
  - Overall Footprint: **`32.40 m × 12.60 m`** → **`1,037 × 403 u`**
  - Concrete Foundation Piers: **`0.90 m`** high → **`29 u`** raised floor (3 short steps up at each of the 3 entrances!)
  - Covered Perimeter Veranda: **`1.80 m`** wide → **`58 u`** wrap-around open walkway supported by timber posts under deep overhanging hip-roof eaves!
  - Wall Elevation: `0.72 m` (`23 u`) timber wainscot + `1.35 m` (`43 u`) continuous louvered/casement window strip + `0.96 m` (`31 u`) transom/eave band = `3.03 m` (`97 u`) ceiling height; roof ridge at `+208 u`.
  - **Interior Room Layout (Direct from Blueprint):**
    - **East Wing:** Open **Sick Bay (`病室`)** `16.2 × 7.2 m` (`518 × 230 u`) with central aisle and iron hospital cots / privacy screens as cover.
    - **West Wing (Grid of 6 Rooms off central corridor):** Watch Room (`当直室`, `115×115 u`), 2× Private Rooms (`小室`, `115×115 u`), Examination Room (`診察室`), Lab (`検査室`), Stores (`倉庫`).
- **Multiplayer Value:** Incredible CQB pavilion with **360° wrap-around veranda sightlines**, long window banks for vaulting/shooting, and multiple entry stairs (zero one-way choke!). Can be instanced 2–3 times across the Kuchua hospital plateau!

```text
          |<------------------------ 1,037 u (32.4 m) ------------------------>|
          +--------------------------------------------------------------------+ ---
          |  [Stairs]             OPEN COVERED VERANDA (58 u)                  |  ^
          |  +---------+---------+---------+--------------------------------+  |  |
          |  |  Watch  | Private | Private |                                |  |
[Stairs]==|  |  Room   |  Room 1 |  Room 2 |                                |  | 403 u
          |  +---  ----+---  ----+---  ----+          SICK BAY              |  | (12.6 m)
          |  |     Corridor (64u)                 518 x 230 u (16.2x7.2 m)  |==|=[Stairs]
          |  +---  ----+---  ----+---  ----+                                |  |
          |  |  Exam   |   Lab   |  Stores |                                |  |  |
          |  +---------+---------+---------+--------------------------------+  |  v
          |                OPEN COVERED VERANDA (58 u)    [Stairs]             | ---
          +--------------------------------------------------------------------+
```

---

### 2. Seaplane Base Headquarters & Communications Building (`allies_hq`)
- **Real Site:** Surviving blast-resistant concrete headquarters building at Nukan Seaplane Base (GPS `7.36446, 151.8759`, StoryMap #47).
- **References:** [`19_seaplane_base_hq_comms_1.jpg`](./reference/buildings/19_seaplane_base_hq_comms_1.jpg) · [`_2.jpg`](./reference/buildings/19_seaplane_base_hq_comms_2.jpg) · [`_3.jpg`](./reference/buildings/19_seaplane_base_hq_comms_3.jpg)
- **Dimensions:** `18 × 12 m` → **`576 × 384 u`**, single-story heavy reinforced concrete (`16 u` thick walls) + flat-roofed cantilevered concrete colonnade veranda (`96 u` deep) on square concrete piers along the road & lagoon faces.
- **Distinctive Details:** Low-pitched monolithic concrete gable roof (bomb-resistant!), recessed double riveted steel blast doors (`88 × 112 u`), steel storm shutters on windows, raised concrete plinth with 3 entry steps.
- **Reuse Potential:** The same *IJN Blast-Resistant Concrete Admin* architectural archetype also fits the **Comms Center Bunker (`comms_ridge`)**, **Seaplane Power Plant (`24_seaplane_power_plant.jpg`)**, and **Oxygen/Acetylene Filling House (`23_seaplane_oxygen_acetylene_bldg.jpg`)** with modular roof/vent variations!

---

### 3. 1928 Chuuk Civil Hospital (`dublon_town` / `aa_battery` road)
- **Real Site:** *Nanyo-cho Truk Hospital* built in 1928 (GPS `7.375623, 151.889759`, StoryMap #84).
- **References:** [`37_chuuk_civil_hospital_1928_1.jpg`](./reference/buildings/37_chuuk_civil_hospital_1928_1.jpg) · [`_2.jpg`](./reference/buildings/37_chuuk_civil_hospital_1928_2.jpg) · [`_3.jpg`](./reference/buildings/37_chuuk_civil_hospital_1928_3.jpg)
- **Dimensions:** `24 × 11 m` → **`768 × 352 u`** main wing + projecting front gabled portico (`192 × 128 u`) resting on twin tapered circular concrete columns framing a semicircular arched doorway!
- **Details:** Twin fluted concrete gate piers (`32×32×72 u`) flanking the gravel driveway, corrugated metal hip/gable roof with wooden louvered attic vents, concrete rain-hoods over tall casement windows, enterable reception hall + twin ward wings.

---

### 4. 4th Fleet Naval Headquarters Command Office & Gatehouse (`axis_hq` / `navy_hq_hills`)
- **Real Site:** Admiral Yamamoto's / Vice Admiral Hara's 4th Fleet HQ on Kuchua (GPS `7.3834–7.3842, 151.8844–151.8860`, StoryMap #12–14).
- **References:** [`09_4th_fleet_navy_hq_residence_1..3`](./reference/buildings/09_4th_fleet_navy_hq_residence_1.png) · [`10_4th_fleet_navy_hq_office_1..3`](./reference/buildings/10_4th_fleet_navy_hq_office_1.jpg)
- **Compound Layout:**
  - **Formal Gatehouse & Stone Gate Posts** (`240 u` vehicle opening with flanking concrete guard box + pre-war Taisho memorial stone tablet).
  - **Two-Story Concrete & Timber Command Building (`832 × 448 × 288 u`):** Raised concrete ground floor with colonnade porch, upper timber/stucco staff operations floor with perimeter balcony overlooking Mwanon Bay, interior central staircase (`16 u` risers, walkable ramp `col_*`), and rooftop observation deck!
  - **Flagpole Plaza** (`concrete octagonal flag plinth` in central courtyard) + **Concrete Galley & Rear Reinforced Bunker**.

---

### 5. Dublon Town Modular Japanese Street Set (`dublon_town`)
- **Real Source:** 1935 pre-war street photos ([`02_natsushima_town_waterfront_1935.png`](./reference/buildings/02_natsushima_town_waterfront_1935.png), [`03_natsushima_school_1931.png`](./reference/buildings/03_natsushima_school_1931.png), [`04_tonowas_catholic_church_1932.png`](./reference/buildings/04_tonowas_catholic_church_1932.png), [`30_dublon_town_buildings_1..3`](./reference/buildings/30_dublon_town_buildings_1.png)) and Feb 1944 aerial ([`02_dublon_japanese_base_feb1944.jpg`](./reference/aerials/02_dublon_japanese_base_feb1944.jpg)).
- **4 Core Reusable Town Archetypes (all enterable, `col_*` hulls, HLOD-clustered):**
  1. **`jp_shop_house` (`320 × 256 × 224 u`):** 2-story *machiya*-inspired tropical wood/plaster storefront with corrugated awning over the sidewalk, sliding door openings, and 2nd-floor balcony overlooking Dublon's narrow streets.
  2. **`jp_navy_warehouse` (`768 × 320 × 208 u`):** Long corrugated-metal/timber gable-roof Kinchubu naval supply warehouse & Seaplane assembly hangar (seen in clean parallel rows in `02_dublon_japanese_base_feb1944.jpg` & `03_dublon_seaplane_base_feb1944.jpg`), wide double drive-through sliding doors (`160 × 144 u`), clerestory roof ridge monitor!
  3. **`jp_school_municipal` (`640 × 288 × 192 u`):** Pre-war Natsushima School / Municipal Office (`03_natsushima_school_1931.png`, `05_municipal_office_school_1.jpg`) — raised concrete verandah, wide bank of wooden classroom windows, corrugated hipped roof.
  4. **`dublon_catholic_church` (`512 × 288 × 320 u`):** Distinct whitewashed timber/concrete gable church with central bell cupola (`04_tonowas_catholic_church_1932.png`) serving as a vertical skyline landmark inside Dublon Town!

---

### 6. Truk Shinto Shrine & Stepped Hillside Terrace (`aa_battery` lower slope)
- **Real Site:** Truk Shrine (`トラック神社`, GPS `7.374937, 151.8914`, StoryMap #74–75).
- **References:** [`31_truk_shrine_concrete_stairs.jpg`](./reference/buildings/31_truk_shrine_concrete_stairs.jpg) · [`32_truk_shinto_shrine_1.png`](./reference/buildings/32_truk_shinto_shrine_1.png) · [`_2.jpg`](./reference/buildings/32_truk_shinto_shrine_2.jpg)
- **Exact Dimensions:**
  - **Grand Concrete Staircase:** `128 u` wide (`4 m`), stepped flights climbing `~256 u` vertical elevation from the coastal road through stone retaining walls and a **concrete/timber Torii gate** (`160 u` wide × `192 u` tall).
  - **Shrine Sanctuary (`Honden`):** Exact real foundation **`9.0 m × 7.4 m`** (`288 × 237 u`) on a raised stone plinth, traditional swept timber gable roof, open front veranda, backed by a **concrete hilltop bunker directly behind the shrine** (`Site #121`)!

---

### 7. Nenengua 12.7 cm Type 89 Dual-Purpose AA Battery (`aa_battery`)
- **Real Site:** Four concrete gun emplacements, command post, generator house, octagonal water tank, and Barracks 'Esa' on Nenengua Hilltop (GPS `7.375–7.3765, 151.8945–151.897`, StoryMap #78–82).
- **References:** [`34_127mm_aa_battery_overview_1..3`](./reference/buildings/34_127mm_aa_battery_overview_1.jpg) · [`35_127mm_aa_gun_revetment.jpg`](./reference/buildings/35_127mm_aa_gun_revetment.jpg) · [`36_127mm_type89_aa_gun_1..3`](./reference/buildings/36_127mm_type89_aa_gun_1.jpg)
- **Emplacement Schematic (4 Circular Pits, 20–30 m apart):**
  - **Concrete Revetment Pit:** Outer diameter **`10 m` (`320 u`)**, inner gun well `8.2 m` (`262 u`), parapet wall `1.4 m` (`45 u`) tall with **6 recessed ready-ammo shell lockers** cast around the inside wall and a sunken rear ammo-entry ramp!
  - **Centerpiece Gun Prop (`gun_type89_127mm`):** Authentic **Twin-Barrel Type 89 12.7 cm/40 Naval Dual-Purpose Gun Mount** (`36_127mm_type89_aa_gun_1.jpg`) with curved open-back armored steel gun shield, twin elevation barrels, training handwheels, and rear climbing rungs! (2 pits hold intact twin guns; 1 pit holds a bomb-damaged gun; 1 pit is an authentic empty concrete pit just like Site #81!)
  - **Fire-Control Command Post (`aa_fire_control` objective):** Raised octagonal concrete lookout pit (`224 u` dia) housing a twin-arm **Stereoscopic Optical Rangefinder**, speaking-tube stanchion, and tall radio mast—destructible/rebuildable for `radar_intel`!

---

### 8. Heavy Maritime & Fuel Infrastructure (World Brushes + Key Props)

| Structure | Real Dimensions | ETGold Scale | Reference | Construction Method |
| --- | --- | --- | --- | --- |
| **Kuchua Stone Causeway (`クツワ橋`)** | `~400 m` long × `~6–7 m` wide | `~10,500–12,800 u` long × `224 u` wide (plus `320 u` passing bays) | [`08_kuchua_stone_causeway_1.jpg`](./reference/buildings/08_kuchua_stone_causeway_1.jpg), [`02_dublon_japanese_base_feb1944.jpg`](./reference/aerials/02_dublon_japanese_base_feb1944.jpg) | Permanent stone/basalt rubble abutments (world brushes) + **center `1,024 u` destructible bridge span** (`egw_objective` `kuchua_causeway`, intact + wrecked `.glb` pair) |
| **Twin Seaplane Ramps (West & East)** | Each `40 m` wide × `50 m` long | `1,280 × 1,600 u` (gentle `1:10` slope from `Z = +48` down to `Z = -96`) | [`20_seaplane_base_west_ramp_1.png`](./reference/buildings/20_seaplane_base_west_ramp_1.png), [`03_dublon_seaplane_base_feb1944.jpg`](./reference/aerials/03_dublon_seaplane_base_feb1944.jpg) | Sloped pre-cast concrete slab world brushes — ideal drive-in/drive-out ramps for amphibious tractors! |
| **Seaplane Central Pier & Kokuso Crane Dock** | `60 m` long × `8 m` wide | `1,920 × 256 u` concrete piers + **10-ton rotating steel wharf crane** (`320 u` tall) at pier head | [`21_seaplane_base_central_pier_1.png`](./reference/buildings/21_seaplane_base_central_pier_1.png), [`22_seaplane_kokuso_crane_dock.png`](./reference/buildings/22_seaplane_kokuso_crane_dock.png) | Concrete deck/piling world brushes + authored `wharf_crane_10t.glb` (with `col_clip_metal_*` lattice boom + solid cab/pedestal!) |
| **10,000-Ton Heavy Fuel Oil Tanks** | `~50 m` dia (scaled to `24–32 m` for tight compound pacing, `768–1,024 u` dia × `288 u` high!) | 2 intact riveted steel cylindrical tanks + 1 bomb-buckled smoking wreck inside circular earth/concrete blast berms | [`01_ww2_japanese_fuel_tank_natsushima.jpg`](./reference/buildings/01_ww2_japanese_fuel_tank_natsushima.jpg), [`27_10000ton_oil_tank_intact_1.jpg`](./reference/buildings/27_10000ton_oil_tank_intact_1.jpg), [`28_10000ton_oil_tank_damaged.jpg`](./reference/buildings/28_10000ton_oil_tank_damaged.jpg) | Authored `.glb` tanks with exterior spiral steel catwalk (`col_ladder_*` / ramp) to roof observation parapet + ruptured blast entry on the damaged tank! |
| **Shoreline Concrete Pillboxes (IJN Type)** | `~4.5 × 4.5 × 2.5 m` | `144 × 144 × 88 u` octagonal/square reinforced concrete casemate, `18 u` walls, twin wide horizontal firing slits (`64 × 18 u`), rear baffled crawl/crouch door | [`14_shoreline_pillbox_north.jpg`](./reference/buildings/14_shoreline_pillbox_north.jpg), [`16_shoreline_pillbox_west.jpg`](./reference/buildings/16_shoreline_pillbox_west.jpg), [`18_nukuno_concrete_pillbox.jpg`](./reference/buildings/18_nukuno_concrete_pillbox.jpg) | Authored `ijn_pillbox.glb` sized directly around `misc_mg42` mounting rules (floor-to-slit height `48 u`, gunner standing room `>= 64 u` behind gun!) |
