# Dublon Island — Technical World Architecture & Dynamic Multi-Objective Design Plan

This document specifies the `.egw` technical layout, **3-stage Wolfenstein: Enemy Territory asymmetric Objective Assault campaign**, parallel multi-objective gating, recapturable forward capture flags, **7 dynamic world-changing battlefield events**, land/amphibious/3-boat vehicle progression, and engine budget for **Dublon Island**.

---

## 1. World Coordinate Grid, Terrain Tiles & Elevation Bands

All coordinates follow id Tech 3 right-handed **`+Z`-up** (`+X` = East, `+Y` = North, `+Z` = Up; `32` Quake units = `1.0 m`).

- **World Footprint:** `65,536 × 65,536` Quake units (`X ∈ [-32,768, +32,768]`, `Y ∈ [-32,768, +32,768]` = **2.048 km × 2.048 km**), centered on Mwanon Bay / Nemwanom (`~7.376° N, 151.886° E`).
- **Precision Safety:** Strictly inside ETGold's `±40,000` recommended `f32` precision band (`docs/modding/world-authoring.md` §3).
- **Tiled Terrain (`EHF1`):** `4 × 4` seamless heightfield tiles (`16` tiles total, `16,384 × 16,384` u per tile) at **`257 × 257` samples per tile** (`64`-unit horizontal sample spacing — identical vertex resolution to Iron Valley).
- **Height Range:** `min_z = -512.0` u (`-16 m`, deep anchorage/bay floor) to `max_z = +3,584.0` u (`+112 m`, central-west volcanic peaks of Mt. Tonomwan & Mt. Tonofefan rising inside the island).
- **360° Circumnavigable Island-in-the-Sea:** All island landmass fits inside `X ∈ [-20,500, +20,500]`, `Y ∈ [-19,500, +20,500]`, surrounded on all four sides (North, South, East, and West) by `12,000+ u` (~375 m) of open navigable ocean (`Z = 0.0` `CONTENTS_WATER`), seamlessly extended to the far horizon on every side by `[world.skybox_3d]` (`models/dublonisland/skybox_horizon.glb`). See [`COORDINATES.md`](./COORDINATES.md) for the full coordinate master plan.

### Elevation Bands (Z-Up Quake Units)

| Band | Z Range (u) | Meters | Real-World Feature & Gameplay Role |
| --- | ---: | ---: | --- |
| Deep Anchorage & Bay Channel | `-512 .. -96` | `-16 .. -3 m` | Navigable water for all 3 `watercraft` boat classes, `amtrac_lvt` & swimming |
| Shallow Coral Reef Flat & Mangrove | `-96 .. -24` | `-3 .. -0.75 m` | Shallow-draft `motor_dinghy` routes, amphibious crossings & wading |
| Sea Level Surface | `0` | `0 m` | Lagoon water plane (`CONTENTS_WATER`) |
| Reclaimed Coral Aprons, Docks & Causeway | `+48 .. +112` | `+1.5 .. +3.5 m` | Seaplane apron, piers, fuel dock, Dublon Town waterfront, Kuchua Causeway deck |
| Lower Coastal Terraces | `+128 .. +448` | `+4 .. +14 m` | Dublon Town upper streets, Oil Tank Farm pads, Comms Center, 4th Fleet HQ plaza, Naval Hospital plateau |
| Mid-Slope Fortified Ridges | `+448 .. +1,024` | `+14 .. +32 m` | Roro IJA 52nd Div HQ, Truk Shinto Shrine terraces, Admiral's Hilltop Bunkers, 100 m Comms Tunnel hillside |
| Commanding AA High Ground | `+1,280 .. +1,728` | `+40 .. +54 m` | Nenengua Hilltop (12.7 cm Type 89 AA Battery, Rangefinder Lookout, Barracks 'Esa') |
| Western Volcanic Backdrop Rim | `+2,048 .. +4,608` | `+64 .. +144 m` | Impassable steep jungle cliffs of Mt. Tonomwan & Mt. Tonofefan forming the western boundary |

---

## 2. Game Mode: Classic W:ET Asymmetric Multi-Stage Objective Assault

Rather than a symmetrical conquest tug-of-war, **Dublon Island** plays as a **large-scale Wolfenstein: Enemy Territory Objective Assault map** (`worldspawn.egw_defending_team = "axis"`, `timelimit = 30–35 min`):

- **Allies (Attackers)** launch an amphibious & overland assault northward from **Nukan Seaplane Beachhead** across three escalating stages toward the **4th Fleet Naval Citadel & Kuchua Naval Hospital**.
- **Axis (Defenders)** hold layered fortifications, tunnels, and coastal batteries; Axis win if the `timelimit` expires before all Stage 3 final objectives complete.
- **Parallel Multi-Objective Stages (Built for Large Player Counts):** Every stage puts **2 to 3 simultaneous primary objectives** in play across wide fronts (land, tunnels, and water) so 32–128 players naturally split into coordinated strike squads instead of grinding at one bottleneck—and **all primary objectives in a stage must complete (`requires_objectives "a;b;c"`)** to unlock the next stage!
- **Recapturable Forward Area Flags + Permanent Stage Lock-Ins:**
  - Each stage features a **contested forward area capture flag** (e.g., *Dublon Town Square*, *Comms Ridge Courtyard*, *Naval Hospital Plaza*) that either team can capture and recapture to claim forward infantry spawns—classic W:ET *Oasis* / *Battery* forward-flag tension.
  - Once the attackers blow that stage's permanent breach objectives, **the captured area locks permanently to Allies**, activating permanent Allied forward spawns and forward boat/armor/jeep pads while pushing Axis back to the next defensive line!
- **Engine Mapping Note:** Multi-ID `requires_objectives` gating, `egw_defending_team`, `egw_win_objectives`, `egw_objective`, `egw_carryable`, `egw_dropoff_zone`, stage-gated `team_CTF_*spawn`/`vehicle_spawn`, and the full trigger graph (`on_destroyed_target` → `target_relay`, `target_delay`, `func_door`, `func_door_rotating`, `func_static`, `func_explosive`, `trigger_hurt`, `target_speaker`) are **already native in ETGold**. For the recapturable-until-stage-locked forward flags, wire `team_WOLF_checkpoint` (or an `egw_capture_flag` extension with `lock_on_objectives`) in the Native `.egw` host so forward flags flip cleanly on touch/hold and permanently lock when their stage's `requires_objectives` complete.

### Campaign Progression Diagram (South → North)

```text
  STAGE 1: BREACH THE SOUTHERN PERIMETER  (All 3 required to unlock Stage 2)
  ==========================================================================
  [Allies Beachhead HQ: Nukan Seaplane Base — Tanks, Trucks, Jeeps, Amtracs, 3 Boat Classes]
       │
       ├──(West)───> [1A] Blow 10,000-Ton Oil Tank Manifold (oil_tank_inferno)
       │                   └─> 🔥 DYNAMIC: Oil berm firestorm, ruptured hull shortcut & black smoke plume
       │
       ├──(Center)─> [FLAG] Dublon Town Square (Recapturable Forward Spawn — locks after Stage 1!)
       │             [1B] Breach Harbor Seawall & Anti-Boat Gate (seawall_breach)
       │                   └─> 💥 DYNAMIC: Steel boom chains sink; boats/gunboats enter inner harbor!
       │
       └──(East)───> [1C] Sabotage Nenengua 12.7 cm AA Magazine (aa_battery_sabotage)
                           └─> 💥 DYNAMIC: Secondary gun-pit blasts, cliff road slide, kills Axis radar!
                                  │
      ════════════ ALL 3 COMPLETE → STAGE 1 LOCKS PERMANENTLY TO ALLIES ════════════
      (Allies permanently unlock Dublon Town & Main Fuel Dock forward spawns, Tanks, Amtracs & Boats)
                                  │
  STAGE 2: CROSS MWANON BAY & CRACK THE RIDGES  (Both required to unlock Stage 3)
  ===============================================================================
       ├──(Center)─> [FLAG] Comms Ridge Courtyard (Recapturable Forward Spawn — locks after Stage 2!)
       │             [OPTIONAL DYNAMIC] Detonate 100 m Tunnel Sea-Sluice Valve (comms_sluice_valve)
       │                   └─> 🌊 DYNAMIC: Tunnel floods +64 u chest-deep, kills MG campers, red lights!
       │             [2A] Rebuild Kuchua Causeway Span (constructible) + Blow 4th Fleet Stone Gatehouse
       │                  (causeway_gatehouse, permanent) — OR flank by Gunboat / Troop Launch / Dinghy!
       │
       └──(West)───> [2B] Collapse Roro IJA 52nd Div Underground HQ (roro_hq_collapse, permanent)
                           └─> 🪨 DYNAMIC: 5 s rumble siren → bunker roof caves in, kills everyone inside!
                                  │
      ════════════ BOTH COMPLETE → STAGE 2 LOCKS PERMANENTLY TO ALLIES ════════════
      (Allies permanently unlock 4th Fleet Bridgehead & Roro West Bypass forward spawns on North shore)
                                  │
  STAGE 3: ASSAULT THE 4TH FLEET CITADEL & NAVAL HOSPITAL  (egw_win_objectives — ALL 3 TO WIN!)
  =============================================================================================
       ├──(East)───> [FLAG] Naval Hospital Veranda Courtyard (Recapturable Forward Spawn + Hospital Pier)
       │             [3A] Detonate Hospital Munitions & Rail Depot (hospital_munitions_dump)
       │                   └─> 💥 DYNAMIC: Exploding minecart chain blows out NE cliff pillbox from behind!
       │
       ├──(NW)─────> [3B] Collapse 4th Fleet Hilltop Command Bunker (citadel_bunker_collapse)
       │                   └─> 💥 DYNAMIC: Bunker cave-in + giant Radio Mast topples 85° into a walkway ramp!
       │
       └──(Center)─> [3C] Steal 2x Combined Fleet Cipher Books (cipher_books) from 4th Fleet HQ 2nd Floor
                          & Extract by Boat/Jeep to Mwanon Bay Signal Pier (cipher_extraction)
                                  │
                         ALLIES WIN THE ROUND! (Axis win if timelimit expires)
```

---

## 3. Complete Objective Roster (`egw_objective`, `egw_carryable`, `egw_dropoff_zone`)

`worldspawn` keys:
- `egw_defending_team "axis"`
- `egw_win_objectives "citadel_bunker_collapse;hospital_munitions_dump;cipher_extraction"`

| Stage | `objective_id` | Type / Kind | Team / Rebuildable | `requires_objectives` | Gameplay Role & Dynamic Effect |
| :---: | --- | --- | --- | --- | --- |
| **1** | `oil_tank_inferno` | `egw_objective` (`destructible`) | Axis / `rebuildable "0"` | *(none)* | Destroys Oil Tank Farm manifold. Triggers **Dynamic Event #1** (firestorm, ruptured walkable tank hull, collapsed pipeline barricade, permanent smoke plume). |
| **1** | `seawall_breach` | `egw_objective` (`destructible`) | Axis / `rebuildable "0"` | *(none)* | Blows Dublon Harbor concrete seawall gate. Triggers **Dynamic Event #2** (sinks steel anti-boat boom chains, opening Mwanon Bay boat lane). |
| **1** | `aa_battery_sabotage` | `egw_objective` (`destructible`, `effect "radar_intel"`) | Axis / `rebuildable "0"` | *(none)* | Blows Nenengua 12.7 cm Fire-Control & Magazine. Triggers **Dynamic Event #3** (gun-pit secondary cook-offs, rear cliff slide, disables Axis south radar). |
| **1** | `flag_dublon_town` | Forward Capture Flag | Recapturable → Locks Allies | *(locks after Stage 1)* | Grants forward infantry spawns in Dublon Town square; recapturable by Axis until all three Stage 1 objectives complete. |
| **2** | `kuchua_causeway` | `egw_objective` (`constructible`, `effect "bridge"`) | Allies / `rebuildable "1"` | `oil_tank_inferno;seawall_breach;aa_battery_sabotage` | Rebuildable center span of the 400 m Kuchua Stone Causeway (Axis engineers can dynamite it again to stall Allied armor!). |
| **2** | `bay_footbridge_w` / `_e` | `egw_objective` (`constructible`, `effect "bridge"`) | Allies / `rebuildable "1"` | `oil_tank_inferno;seawall_breach;aa_battery_sabotage` | Optional engineer-built flanking timber footbridges across narrow mangrove/sandbar necks of Mwanon Bay. |
| **2** | `comms_sluice_valve` | `egw_objective` (`destructible`, `satchel "1"`) | Axis / `rebuildable "0"` | `oil_tank_inferno;seawall_breach;aa_battery_sabotage` | Optional tactical target inside the 100 m Comms Tunnel. Triggers **Dynamic Event #4** (floods the entire tunnel `+64 u` chest-deep!). |
| **2** | `causeway_gatehouse` | `egw_objective` (`destructible`) | Axis / `rebuildable "0"` | `oil_tank_inferno;seawall_breach;aa_battery_sabotage` | Permanent breach of the northern 4th Fleet Stone Gatehouse blocking vehicle access onto the Kuchua north road. |
| **2** | `roro_hq_collapse` | `egw_objective` (`destructible`) | Axis / `rebuildable "0"` | `oil_tank_inferno;seawall_breach;aa_battery_sabotage` | Permanent demolition of Roro IJA 52nd Div Underground HQ pillars. Triggers **Dynamic Event #5** (full subterranean cave-in killing everyone inside!). |
| **2** | `flag_comms_ridge` | Forward Capture Flag | Recapturable → Locks Allies | Stage 1 → Locks Stage 2 | Contested forward spawn on Comms Ridge at the southern head of Kuchua Causeway. |
| **3** | `citadel_bunker_collapse` | `egw_objective` (`destructible`) | Axis / `rebuildable "0"` | `causeway_gatehouse;roro_hq_collapse` | **Win Obj 1/3:** Blows Admiral's Hilltop Command Bunker. Triggers **Dynamic Event #6** (bunker cave-in + giant Radio Mast toppling into a ramp bridge!). |
| **3** | `hospital_munitions_dump` | `egw_objective` (`destructible`) | Axis / `rebuildable "0"` | `causeway_gatehouse;roro_hq_collapse` | **Win Obj 2/3:** Blows Naval Hospital cliff munitions depot. Triggers **Dynamic Event #7** (exploding minecart chain destroying NE coastal pillbox!). |
| **3** | `cipher_books` → `cipher_extraction` | `egw_carryable` + `egw_dropoff_zone` (`count_target "2"`) | Allies carry / Axis return (`return_secs "30"`) | `causeway_gatehouse;roro_hq_collapse` | **Win Obj 3/3:** Steal 2 Combined Fleet Cipher Books from 4th Fleet HQ 2nd floor and extract them to the Mwanon Bay Signal Pier (by foot, jeep, or boat!). |
| **3** | `flag_hospital` | Forward Capture Flag | Recapturable | `causeway_gatehouse;roro_hq_collapse` | Contested forward spawn in the Naval Hospital Surgical Ward plaza; also activates Hospital Pier boat spawns for the holder. |
| **All** | `cp_oil_depot` / `cp_roro` / `cp_navy_hq` | `egw_objective` (`constructible`, `effect "command_post"`) | Neutral / `rebuildable "1"` | Stage-unlocked | Classic W:ET Command Posts providing faster recharge, local ammo/health supply, and side-flank forward spawns. |

---

## 4. Seven Dynamic World-Changing Battlefield Events (ETGold Entity Wiring)

Every dynamic event uses **zero custom map scripts**—built entirely from ETGold's native `.egw` trigger graph (`on_destroyed_target` → `target_relay`, `target_delay`, `func_door`, `func_door_rotating`, `func_static`, `func_explosive`, `trigger_hurt`, `target_speaker`):

1. **🔥 Event #1 — Oil Tank Farm Inferno & Hull Rupture (`oil_tank_inferno`):**
   - `on_destroyed_target` fires `oil_klaxon` (`target_speaker`) → `target_delay (2.5s)` → `oil_berm_blast` (`func_explosive`, `dmg 350`, `radius 512`) + `oil_fire_hurt` (`trigger_hurt`, Start Off, `dmg 25` Slow 1 Hz for 20 s before toggling off via a second `target_delay`) + `oil_tank_wall_intact`/`oil_tank_wall_breached` (`func_static` toggle opening a walkable shortcut right through the blackened tank shell!) + `oil_pipeline_barricade` (`func_explosive` opening the armor road).
2. **💥 Event #2 — Harbor Anti-Boat Boom Detonation (`seawall_breach`):**
   - `on_destroyed_target` shatters the concrete harbor gate (`func_explosive`), triggers `harbor_boom_chains` (`func_door`, `angle -2` downward, `wait -1`, `speed 64`) sinking the floating steel mine-boom below `Z = -128 u`, clearing a wide navigation channel for **Gunboat Carriers** and **Troop Launches** to storm Mwanon Bay directly from Allies HQ!
3. **💥 Event #3 — Nenengua AA Magazine Cook-Off & Cliff Slide (`aa_battery_sabotage`):**
   - `on_destroyed_target` chains three staggered `target_delay (0.6s, 1.4s, 2.2s)` blasts inside the 12.7 cm gun pits (`func_explosive` ammo crates + brief `trigger_hurt`), while `aa_cliff_landslide` (`func_static`, Start Invisible) drops massive volcanic boulders across the Axis upper switchback road—cutting off Axis vehicle reinforcements to Enin Hill!
4. **🌊 Event #4 — Flooding the 100 m Communications Tunnel (`comms_sluice_valve`):**
   - Located in the central Generator Hall of the **100 m Communications Tunnel**, a reinforced concrete sea-sluice wall holds back a tidal surge reservoir.
   - When blown (`satchel "1"` or dynamite), `tunnel_flood_alarm` (`target_speaker`) gives a **4-second warning**, then:
     - `tunnel_surge_hurt` (`trigger_hurt`, Start Off + Once, `dmg 200`) sweeps out defenders camped at the sluice mouth;
     - `tunnel_flood_water` (`func_door`, `CONTENTS_WATER` brush, `angle -1` straight UP, `speed 18`, `wait -1`) **smoothly raises the tunnel water level by `+64 u`** (from `10 u` ankle-deep to `74 u` chest/neck-deep across the full 110 m bore!);
     - Lower tunnel lights toggle off (`func_static` lamp swaps) leaving moody emergency illumination. The tunnel permanently shifts from a fast dry-ish sprint corridor to a tense **deep flooded swim/wade infiltration route**!
5. **🪨 Event #5 — Roro IJA Underground HQ Total Cave-In (`roro_hq_collapse`):**
   - Planting dynamite on the central concrete bunker support columns inside Roro's underground command war room triggers a **5-second seismic rumble & dust-cloud warning** (`target_speaker` + `target_delay (5.0s)`):
     - `roro_cavein_kill` (`trigger_hurt`, Start Off + Once, `dmg 999`, `spawnflags 8` No Protection) **instantly crushes every player still trapped inside the subterranean war room**;
     - `roro_cavein_rubble` (`func_static`, Start Invisible) toggles solid & visible, permanently sealing the collapsed chamber with giant basalt boulders and shattered concrete slabs while exposing a blasted hillside trench shortcut above it!
6. **🗼 Event #6 — 4th Fleet Citadel Cave-In & Falling Steel Radio Mast Bridge (`citadel_bunker_collapse`):**
   - Detonating the Admiral's Hilltop Air-Raid Tunnel collapses the bunker interior (`trigger_hurt` `dmg 999` + `func_static` roof slabs) AND fires `citadel_radio_mast_fall` (`func_door_rotating`, `X-Axis Hinge`, `distance 85`, `speed 36`, `wait -1`, `dmg 500` crusher):
   - The towering **4th Fleet Steel Radio Mast** groans and **topples across the courtyard**, crashing onto the 2nd-floor balcony of the **4th Fleet Naval HQ** to create a **brand-new walkable steel truss ramp** straight into the **Cipher Books** room!
7. **🚂 Event #7 — Naval Hospital Narrow-Gauge Ordnance Rail Chain (`hospital_munitions_dump`):**
   - Blowing the cliff munitions bunker beside the Rock-Crushing Platform ignites four loaded narrow-gauge ordnance minecarts (`target_delay` `0.4s / 0.8s / 1.2s / 1.6s` → `func_explosive`), culminating in a massive blast that **blows the rear wall off the Northeast Shoreline Concrete Pillbox**, opening an uncontested boat beachhead directly onto Kuchua's north shore!

---

## 5. Vehicles, Amphibious Craft & 3 Distinct Boat Classes

All vehicles use ETGold's data-driven `.vehicle.toml` schema (`class = "tracked" | "wheeled" | "watercraft" | "amphibious"`), with forward vehicle and boat pads unlocking automatically via `requires_objectives` as Allies advance through Stages 1 → 2 → 3!

| Vehicle | Class | Crew | Stage & Pad Allocation | Historical Inspiration & Handling |
| --- | --- | ---: | --- | --- |
| **Motorized Dinghy (`motor_dinghy`)** | `watercraft` | **2** | **Stage 1:** 2 Allies HQ, 2 Axis North Pier; **Stage 2+:** +2 Dublon Office Dock, +1 Roro Mangrove Shore | Fast, shallow-draft **2-man outboard skiff/dinghy** (stern helmsman + bow scout firing personal weapon, `~420 u/s`, `120 HP`); threads shallow reefs and mangrove channels for covert engineer raids and fast **Cipher Book** boat extractions! |
| **6-Man Troop Launch (`troop_launch`)** | `watercraft` | **6** | **Stage 1:** 2 Allies HQ, 2 Axis North Pier; **Stage 2+:** +2 Main Fuel Dock; **Stage 3:** +1 Hospital Pier | Unarmed **6-man open-well squad carrier** (stern helmsman + 5 squad benches firing personal weapons over low gunwales, `~340 u/s`, `260 HP`); rapid amphibious squad insertion across Mwanon Bay when the Causeway is down or contested. |
| **6-Man Bow-Turret Gunboat Carrier (`gunboat_carrier`)** | `watercraft` | **6** | **Stage 1:** 1 Allies HQ, 1 Axis North Pier; **Stage 2+:** +1 Main Fuel Dock (after `seawall_breach`); **Stage 3:** +1 Hospital Pier | Armored **6-man assault carrier with a front-mounted shielded bow gun turret** (aft helmsman + bow turret gunner with `±135°` forward arc heavy MG/autocannon + 4 center-well squad seats, `~300 u/s`, `420 HP`); suppresses coastal pillboxes and escorts landings. |
| **Amphibious Assault Tractor (`amtrac_lvt`)** | `amphibious` | **6** | **Stage 1:** 2 Allies HQ Seaplane Ramps; **Stage 2+:** +1 Oil Depot Fuel Dock | LVT-2 / Ka-Mi tracked amphibious carrier: climbs concrete seaplane ramps and sandy beaches (`~380 u/s`), swims across Mwanon Bay (`~240 u/s`), 6 seats + pintle MG. |
| **Light Recon Cars (`light_car`)** | `wheeled` | **4** | 3 per HQ + 1 per unlocked forward spawn (Dublon Town, Roro, Navy HQ Bridgehead) | Fast 4-seat field car (`maps/ironvalley/vehicles/light_car.vehicle.toml`); ideal for rapid flanking and **Cipher Book** getaway runs. |
| **Team Tanks (`vehicle_role "tank"`)** | `tracked` | 2–3 | 2 per HQ + 1 Allied forward tank pad at Oil Depot (unlocked after Stage 1) | Medium/light Pacific armor (`allied_tank` / `axis_tank`). |
| **Transport Trucks (`vehicle_role "transport_truck"`)** | `wheeled` | 6 | 2 per HQ | Squad logistics along the coastal ring road and Causeway. |

### Fixed MG42 Emplacements (`misc_mg42`, Cap: 48) & Supply Cabinets

- **38 `misc_mg42` emplacements** across coastal pillboxes, Dublon Town barricades, Nenengua AA perimeter, Kuchua Causeway passing bays, 100 m Tunnel mouth, Roro approach, 4th Fleet Gatehouse, and Naval Hospital shoreline pillboxes.
- **20 Health + Ammo Cabinet pairs (`40` entities)** anchored at HQs, forward spawn areas, Command Posts, and major fortified strongpoints.

---

## 6. Jungle Fieldcraft, Sightlines & Atmosphere

- **Sightline Discipline:** Urban pockets (`600–1,400 u`) in Dublon Town, dense tropical canopy + bamboo sightline hedges + volcanic basalt terrace walls (`1,000–2,000 u` rooms) on ridges, and sandbag passing bays + wrecked truck cover across the 400 m Kuchua Causeway (median distance to hard cover `<= 300 u`).
- **Playable Bounds:** `[world.bounds] mode = "both"`, `return_timeout_secs = 10.0`, western rim bounded naturally by Mount Tonomwan & Mount Tonofefan (`Z > 2,000 u`), outer lagoon trigger perimeter `~150 m` past piers/reefs.
- **Lighting & 3D Skybox:** Late-morning tropical sunlight (`~56°` up, East-Southeast, `[1.0, 0.96, 0.88]`), cool cyan-blue marine horizon haze, clear lagoon water over painted coral reef flats, and `[world.skybox_3d]` featuring **Eten Island's concrete airstrip**, **Moen & Fefan volcanic silhouettes**, Mt. Tonomwan's 340 m peak, and burning/anchored silhouettes of the **Fourth Fleet**!

---

## 7. ETGold Engine Budget Projection

| Resource | ETGold Hard Cap | Dublon Island Projected | Margin |
| --- | ---: | ---: | --- |
| Heightfield Tiles | `256` | `16` (`4×4` @ `257²`) | 6% used |
| Static Prop Instances | `32,768` | `~18,000–24,000` (incl. tropical foliage scatter) | 55–73% used |
| Convex Collision Brushes (`col_*` + world) | `65,536` | `~28,000–38,000` | 43–58% used |
| Inline Brush Submodels (`*N`) | `1,024` | `~90–140` (7 dynamic events: floodwater, cave-in slabs, falling mast, boom chains, explosive barriers, trigger volumes) | < 14% used |
| `egw_objective` Entities | `64` | `15` (12 primary/optional + 3 CPs) | 23% used |
| `egw_carryable` / `egw_dropoff_zone` | `32` / `32` | `2` / `1` (Cipher Books extraction) | < 7% used |
| `misc_mg42` Emplacements | `48` | `38` | 79% used |
| `misc_cabinet_*` Entities | `128` | `40` (20 H+A pairs) | 31% used |
| Custom Vehicles | `64` | `5` (`motor_dinghy`, `troop_launch`, `gunboat_carrier`, `amtrac_lvt`, `light_car`) + built-in team tanks/trucks | 8% used |
