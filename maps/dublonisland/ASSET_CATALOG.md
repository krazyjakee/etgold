# Dublon Island — Complete Prop, Environment Art, Terrain & Vehicle Asset Catalog

Every asset below follows ETGold's strict modding rules (`AGENTS.md`, `docs/modding/world-authoring.md`, and `.agents/skills/etgold-prop-pipeline/SKILL.md`):
- **Zero copyrighted asset extraction:** Reuse stock `pak0.pk3` textures/models **by VFS path only**; author **100% original textures/GLBs** for tropical foliage, Pacific Japanese concrete/timber/corrugated surfaces, and custom props.
- **LOD & Collision discipline:** Every authored static prop ships LOD0 (with convex `col_*` / `col_clip_*` hulls passing `validate_prop.py`) + LOD1 (zero `col_*` nodes). Transparent lattice/foliage/railing props use `col_clip_*` for movement and thin solid `col_*` only on opaque members.

---

## 1. Direct Reuse from Stock `pak0.pk3` & Iron Valley (Zero New Modeling!)

Maximizing reuse accelerates first playable blockout enormously:

### Reusable Stock `pak0.pk3` Models (via `allow_stock_models = true` + `[world.collision_proxies]`)
- **Combat & Fortification Dressing:** `sandbag1_45.md3` (sandbag arcs), `barbwire.mdc` (coastal barbed wire entanglements), `dragon_teeth_wils.md3` (beach anti-tank obstacles), `misc_mg42` (`mg42.md3` + `mg42b.md3` tripod), `supplystands/stand_ammo` & `stand_health`, `debris/rubble*`.
- **Logistics & Interior Dressing:** `barrel_a.mdc`, `spool_sd/spool.md3` (communications cable reels in the 100 m Comms Tunnel!), `portable_radar_sd` (field radio consoles), stock chairs, desks, crates, lamps, and wrecked `blitz_sd/blitzbody_damaged` trucks.
- **Stock Concrete / Metal / Rock Shaders (Referenced by VFS Name):** `textures/miltary_wall/concrete_m01` & `concrete_c05` (board-formed concrete), `textures/miltary_wall/mroof_m01a` (corrugated steel roofing), `textures/wood/wood_c01` (weathered planks), `textures/liquids_sd/siwa_water` (or custom tropical lagoon water shader).

### Directly Reusable Iron Valley Authored Props (`maps/ironvalley/props/`)
| Existing Prop | Reuse Role on Dublon Island |
| --- | --- |
| `assault_footbridge` | The two Mwanon Bay crossings reuse the built span. Dublon supplies its own `assault_footbridge_unbuilt` with marked engineer cases on both banks. |
| `command_post` / `_unbuilt` | Sector constructible Command Posts (5 sites) |
| `radio_mast` | Twin/triple lattice radio towers at Communications Center (`comms_ridge`) & 4th Fleet HQ |
| `camo_net_canopy` | Jungle camouflage netting over AA ammo dumps, vehicle bays & coastal bunkers |
| `supply_crate`, `tarp_cargo_stack`, `fuel_drum`, `field_generator` | Docks, Kinchubu warehouses, Oil Depot, Seaplane apron, and tunnel generator rooms |
| `fern_clump`, `rock_boulder`, `rock_mossy`, `rock_slab`, `fallen_log` | Tropical jungle undergrowth & volcanic basalt slope dressing (paired with darker basalt tint/new tropical set) |
| `rail_track`, `rail_buffer_stop` | Narrow-gauge minecart railway at the 4th Fleet Naval Hospital Rock-Crushing Platform! |
| `vehicles/light_car` | Fast 4-seat field recon car (`light_car.vehicle.toml`) |

---

## 2. New Terrain Materials & GPU Ground Grass (`[[world.materials]]` + `[[world.grass]]`)

Unlike Iron Valley's 4 temperate layers, Dublon Island requires a **4-channel Pacific Island Splat Set** (100% original seamless 1024² PBR albedo + normal + ORM maps, `uv_world_size = 256..512`, proper `surface_flags`):

| Splat Channel | Material Name | Visual Look | `surface_flags` | Where Used |
| --- | --- | --- | --- | --- |
| `R` (0) | `terrain/coral_sand` | Sun-bleached pale cream/white crushed coral & reef sand | `"sand"` | Packed coral mixed with laterite on the airstrip, seaplane aprons, beaches, shallow reef seafloors (`Z = -96..+64`), Dublon Town unpaved lanes |
| `G` (1) | `terrain/tropical_jungle` | Rich damp dark-green moss, leaf litter & tropical turf | `"grass\|landmine"` | Volcanic hills, ridge clearings, hospital lawns, palm groves |
| `B` (2) | `terrain/volcanic_basalt` | Dark charcoal-brown wet columnar basalt & mossy cliff face | `"rock"` | Steep slopes (`> 28°`), Mt. Tonomwan cliffs, cave entrances, coastal rock shelves |
| `A` (3) | `terrain/laterite_mud` | Reddish-ochre volcanic clay, damp coastal road gravel & mangrove silt | `"gravel"` | Ring road, Nenengua switchback, fuel tank berms, Mwanon Bay mangrove mudflats |

### GPU Ground Grass Layers (`[[world.grass]]`, Original Tropical Alpha Cards)
1. **`tropical_sword_fern`:** Dense arching broad-frond jungle ferns on `terrain/tropical_jungle` slopes (`height 24–42 u`, 3 crossed cards).
2. **`coastal_beach_grass`:** Tufted salt-tolerant pale green sedge along coral sand verges (`edge_bias = 0.7`, `Z = +16..+160 u`).
3. **`jungle_broadleaf_undergrowth`:** Low taro/elephant-ear & wild ginger leaf clumps on damp shaded hillsides (`moisture_bias = 0.6`).
4. **`mangrove_marsh_reeds`:** Tall dark-green coastal sedge lining Mwanon Bay mudflats (`Z = -8..+48 u`).

---

## 3. New Authored Architecture & Fortifications (Blender `.glb` Pipeline)

### Phase P1 — Signature Historical Landmarks (Must-Have for Island Identity)

| Asset Name | Category | Approx. Size (Quake u) | Key Architectural & Collision Details |
| --- | --- | --- | --- |
| `ijn_hospital_ward` | Enterable Building | `1,037 × 403 × 208` | Strict 1:1 from NIDS blueprint (`32.4×12.6 m`): concrete piers, wrap-around veranda, sick bay + 6 west rooms, 3 stairs, HLOD-clustered |
| `ijn_seaplane_hq` | Enterable Building | `576 × 384 × 176` | Heavy reinforced concrete box, cantilevered colonnade veranda, concrete gable roof, riveted steel blast doors (`19_seaplane_base_hq_comms_1.jpg`) |
| `ijn_4th_fleet_hq` | Enterable Building | `832 × 448 × 288` | 2-story Admiral's Command HQ with colonnade ground floor, interior staircase, 2nd-floor balcony overlooking Mwanon Bay |
| `chuuk_civil_hospital` | Enterable Building | `768 × 352 × 192` | 1928 stucco hospital with gabled portico on twin columns, arched entry, twin fluted gate pillars (`37_chuuk_civil_hospital_1928_1.jpg`) |
| `jp_navy_warehouse` | Enterable Building | `768 × 320 × 208` | Kinchubu supply warehouse / Seaplane assembly hangar: corrugated gable roof with ridge vent, wide drive-through sliding doors |
| `jp_shop_house` | Enterable Building | `320 × 256 × 224` | 2-story Natsushima Dublon Town shop/barracks with street awning, wooden louvers, interior stairs & upper balcony (2–3 color variants) |
| `jp_school_municipal` | Enterable Building | `640 × 288 × 192` | Pre-war Natsushima School / Municipal Office with raised verandah & long classroom window bays |
| `dublon_catholic_church` | Enterable Building | `512 × 288 × 320` | Whitewashed Dublon Town church with central bell cupola landmark |
| `truk_shinto_shrine` | Landmark Building | `358 × 308 × 262` | Timber sanctuary on a stone plinth with a swept shingle roof, lattice doors and a paired `truk_torii_gate` (`184 × 30 × 198 u`) |
| `oil_tank_10000t` | Landmark Structure | `896 dia × 288` | Riveted tank with a level gauge, riser, hooded breather and climbable exterior stairs to the roof deck |
| `oil_tank_10000t_damaged` | Landmark Structure | `896 dia × 264` | Buckled tank with broken guardrails, hanging roof sheets and two walk-through breaches (`28_10000ton_oil_tank_damaged.jpg`) |
| `oil_depot_pumps` (+ `_destroyed`) | Objective Prop | `320 × 192 × 128` | Louvered pump house with red valve wheels, then fractured walls and a collapsed roof. The fire trigger supplies the footprint for both flames and smoke. |
| `harbor_seawall_gate` (+ `_wreck`) | Objective Prop | `256 × 64 × 128` | Floodgate with concrete piers, then twisted steel on either side of the breach |
| `comms_sluice_valve` (+ `_destroyed`) | Objective Prop | `98 × 64 × 96` | Sluice housing with red handwheel, then severed pipes and a fallen wheel |
| `causeway_gatehouse` (+ `_destroyed`) | Objective Prop | `288 × 64 × 134` | Steel gate between stone jambs, then broken masonry along the road edges |
| `roro_hq_pillars` (+ `_destroyed`) | Objective Prop | `132 × 132 × 120` | Four banded pillars, then exposed rebar and footings before the cave-in |
| `citadel_bulkhead` (+ `_destroyed`) | Objective Prop | `132 × 160 × 114` | Vaulted bunker entrance, then flattened doors before the gallery collapses |
| `hospital_rail_depot` (+ `_wreck`) | Objective Prop | `196 × 126 × 101` | Stacked freight cases, then charred planks and bent rail fittings |
| `kuchua_bridge_span` (+ `_destroyed`) | Objective Structure | `1,024 × 224 × 96` | Destructible center concrete/stone bridge span of the 400 m Kuchua Causeway (`egw_objective` `bridge`) |
| `aa_gun_revetment` | Fortification | `320 dia × 64` | Circular concrete AA pit with 6 recessed shell niches & rear entry ramp (`35_127mm_aa_gun_revetment.jpg`) |
| `gun_type89_127mm` | Centerpiece Prop | `224 × 128 × 128` | Twin-barrel 12.7 cm/40 Type 89 naval dual-purpose gun mount with curved steel shield (`36_127mm_type89_aa_gun_1.jpg`) |
| `aa_fire_control` (+ `_destroyed`) | Objective Prop | `224 dia × 200` | Octagonal lookout pit and comms mast, then shattered walls and a toppled mast |
| `ijn_pillbox` | Fortification | `144 × 144 × 144` | Shoreline concrete MG casemate with twin low firing slits & 80 × 112 rear entrance (sized for `misc_mg42`) |
| `wharf_crane_10t` | Maritime Landmark | `192 × 192 × 320` | Kokuso Dock 10-ton rotating steel wharf crane (`col_clip_metal_*` lattice boom + solid cab/pedestal) |

### Phase P1b — Modular Subterranean Tunnel & Bunker Kit (Used across all 5 Tunnel Complexes)

| Asset Name | Dimensions (u) | Purpose |
| --- | --- | --- |
| `tunnel_arch_portal_large` | `384 × 192 × 256` | Semicircular board-formed concrete portal with giant open riveted steel blast doors (`25_seaplane_underground_aircraft_bunker_1.jpg`) |
| `tunnel_arch_portal_med` | `208 × 128 × 160` | Standard concrete vaulted tunnel entrance (100 m Comms Tunnel & Admiral's Hilltop Bunkers) with moss staining & headwall wing walls |
| `tunnel_vault_straight` | `256 × 160 × 144` | Modular barrel-vault concrete tunnel ring (`136 u` clear width × `128 u` clear height) with expansion ribs & side pilasters (`39_comms_100m_underground_tunnel_2.jpg`) |
| `tunnel_vault_curve45` / `_t_junction` | `256 × 256 × 144` | 45° bend and T-junction pieces for Comms Tunnel side chambers & Navy HQ tunnel doglegs |
| `tunnel_blast_baffle` | `128 × 24 × 128` | Reinforced concrete interior blast wall blocking exterior explosive splash |
| `cave_portal_basalt` | `160 × 128 × 144` | Rough-hewn volcanic rock cave mouth with heavy timber shoring posts & overhead logs (Roro IJA HQ & Nenengua 7 Caves) |
| `cave_drift_straight` / `_corner` | `192 × 128 × 128` | Timber-shored basalt tunnel module for Roro Underground HQ & Nenengua shortcut |
| `underground_fuel_tank` | `192 × 88 × 96` | Horizontal cylindrical riveted steel diesel tank on twin concrete cradles (`26_seaplane_underground_fuel_tanks.jpg`) |

---

## 4. New Tropical Micronesia Foliage & Biome Art (Phase P2)

Iron Valley's European pines/oaks cannot be used for Truk Lagoon. We need a tight, high-impact **10-piece Micronesian Tropical Foliage & Coastal Kit** (all with original PBR/alpha-card frond textures, wind-friendly silhouette cards, LOD0+LOD1, and `col_wood_*` trunk hulls + `col_clip_*` foliage skirts where sight-blocking):

| Asset Name | Dimensions (u) | Ecological & Gameplay Role |
| --- | --- | --- |
| `palm_coconut_tall` (2 lean variants) | `160 × 160 × 512–640` | Iconic curved coastal coconut palms lining beaches, piers, causeway approaches & Dublon Town |
| `palm_coconut_short` | `144 × 144 × 320` | Mid-story palms breaking sightlines along coastal roads & compounds |
| `tree_breadfruit` | `320 × 320 × 448` | Broad-canopy dark-green Micronesian breadfruit tree (dense lobed leaves; dominant hillside canopy tree seen in `08_kuchua_stone_causeway_1.jpg`) |
| `tree_banyan_jungle` | `384 × 384 × 480` | Buttress-rooted tropical jungle tree with aerial prop roots providing natural trunk cover on volcanic slopes |
| `mangrove_cluster` (2 widths) | `256 × 256 × 160` | Interlocking stilt-rooted coastal mangroves lining Mwanon Bay mudflats (`col_clip_wood_*` stilt roots + thick green canopy) |
| `banana_plant_clump` | `128 × 128 × 144` | Broad tropical banana leaves around Dublon Town gardens & Roro village paths |
| `pandanus_screwpine` | `144 × 144 × 192` | Coastal spiky-frond screwpine on rocky reef bluffs |
| `jungle_bamboo_hedge` | `256 × 64 × 160` | Sight-blocking dense tropical hedge/bamboo screen (Dublon's Pacific equivalent of Iron Valley's `hedgerow`!) |
| `tropical_bush_hibiscus` | `96 × 96 × 64` | Low dense foliage skirt around tree bases, cliff rims & pillboxes (conceals crouched infantry!) |
| `basalt_outcrop_cliff` | `256 × 192 × 160` | Jagged dark volcanic basalt rock cluster with tropical fern/moss cap for ridge hard cover |

---

## 5. New Pacific Military & Maritime Props (Phase P2–P3)

| Asset Name | Category | Role / Placement |
| --- | --- | --- |
| `seaplane_wreck_jake` | Aviation Dressing | Static bomb-damaged Aichi E13A "Jake" floatplane resting on the Nukan Seaplane apron (`col_*` hull + twin floats as cover!) |
| `floatplane_pontoon_rack` | Aviation Dressing | Timber dolly holding spare aluminum seaplane floats inside the 30×30 m Aircraft Storage Cavern |
| `dock_bollard_timber` & `dock_fender_pile` | Maritime | Mooring bollards, coiled hawser rope & weathered creosote pilings along all 5 concrete piers |
| `ijn_searchlight_150cm` | Military | Concrete pad & 150 cm coastal searchlight drum near Nenengua AA Battery (`78_searchlight`) |
| `octagonal_water_tank` | Infrastructure | Concrete octagonal hillside water cistern (`Site #126` on Nenengua Hill & Hospital) |
| `jp_gate_pillars` | Compound Gate | Fluted concrete Japanese military entrance pillars with kanji name plaque (4th Fleet HQ, Civil Hospital, Nenengua Road) |
| `jp_memorial_stele` | Cultural / Historic | Stone monument tablet on stepped base (4th Fleet HQ Taisho memorial, Akaba Hill shrine, Mori Koben memorial) |
| `stone_retaining_wall_seg` | Fieldcraft | Modular dry-laid volcanic basalt terrace wall (`256 × 32 × 48–96 u`) lining hillside roads & shrine approaches |
| `oxygen_cylinder_rack` | Industrial | Steel frame holding upright oxygen/acetylene bottles at the Seaplane Gas Filling Building (`Site #54`) |
| `tunnel_switchboard_desk` | Interior | Military field telephone switchboard, radio transceivers & map table inside the 100 m Comms Tunnel & Roro IJA HQ |
| `hospital_iron_bed` & `medical_screen` | Interior | Wrought-iron naval hospital cots & canvas ward dividers inside the Surgical Ward (`ijn_hospital_ward`) |
| `coastal_barge_wreck` | Maritime Cover | Half-submerged rusted steel lighter / fishing boat resting on the Mwanon Bay reef flat as cover for amphibious crossings |
| `harbor_boom_chains` | Dynamic Event #2 | Floating steel anti-boat boom buoys & heavy chains spanning Dublon Harbor (`func_door` sinking below `Z = -128 u` on `seawall_breach`) |
| `comms_sluice_gate` | Dynamic Event #4 | Heavy riveted iron tidal drainage valve & concrete retaining bulkhead in the 100 m Comms Tunnel Generator Hall (`comms_sluice_valve`) |
| `cavein_rubble_slabs` | Dynamic Events #5–6 | Modular collapsed concrete ceiling slabs & jagged volcanic basalt cave-in boulder clusters (`func_static` Start Invisible) for Roro HQ & Citadel collapses |
| `radio_mast_topple` | Dynamic Event #6 | Hinged 4th Fleet steel truss radio mast with flat walkable spine deck (`func_door_rotating`, `85°` fall into HQ balcony ramp!) |
| `ordnance_minecart` | Dynamic Event #7 | Narrow-gauge steel minecart loaded with naval shells (`func_explosive` chain along the Naval Hospital rock-crusher rail!) |
| `ijn_cipher_books` | Stage 3 Carryable | Bound Imperial Japanese Navy 4th Fleet codebooks & brass dispatch case (`egw_carryable`, `count_target "2"`) |

### 5b. Set-Dressing Kit (`props/dressing/`, built by `build_dressing.py`)

Lived-in detail for buildings, roadsides and the long empty stretches between sites. Every piece
ships LOD0 + LOD1, uses stock `pak0.pk3` surfaces by VFS path plus the small original set in
`props/dressing/textures/` (burlap, palm log, signage, earthwork swatches), and is placed by
`scripts/set_dressing.py` during the map build. The placement pass grounds each footprint on the
terrain and rejects anything that would sit on a road, footpath, brush, building plot, existing
prop, spawn, objective, MG nest or supply cabinet; rejected pieces are listed in the build output.
None of these props is a weapon, spawn or objective.

| Group | Assets | Role / Placement |
| --- | --- | --- |
| Town & civilian life | `jp_rain_cistern`, `utility_pole`, `handcart_rearcar`, `fish_drying_rack`, `copra_drying_tray`, `sake_barrel_stack`, `ceramic_jar_cluster`, `market_stall`, `shop_noren`, `shop_kanban_*` (8 trades), `burned_shop_ruin` | Shop houses (`scripts/town.py`) get a noren in the storefront and, where the trade matches, a pavement kanban; cisterns at eaves, market stalls on the square, pole lines along the town roads |
| Chuukese villages | `chuuk_thatch_hut`, `chuuk_meeting_house`, `outrigger_canoe` | Hamlets of two or three huts with drying racks and jars on flat ground beside the coast roads; canoes drawn up on level strands |
| Civic & shrine | `school_hoanden`, `memorial_stele`, `shrine_offering_box`, `stone_wall_basalt`, `stone_wall_basalt_short` | School portrait repository, roadside memorials, shrine offering box and kazaridaru, basalt kerb walls on steep road cuttings |
| Field fortification | `sandbag_wall`, `sandbag_ring_half`, `coconut_log_bunker`, `log_barricade`, `palm_log_pile`, `air_raid_dugout`, `sentry_box`, `checkpoint_barrier` | Waist-high cover (40–48 u) spaced along open roads; checkpoints at site approaches; walk-in dugouts and log bunkers as hard cover off the roadside. The checkpoint pole stands raised and never blocks vehicles |
| Emplacements & wrecks | `aa_gun_25mm_twin`, `searchlight_150cm`, `truck_wreck_burnt`, `barge_wreck_daihatsu` | Static, unarmed dressing and cover: ringed AA positions at the apron, oil farm, citadel and battery; burnt trucks on road shoulders; weathered Daihatsu barges with ribbed boarding ramps and open wells on four beaches |
| Base infrastructure | `fuel_drum_cluster`, `fuel_pipeline_run`, `octagonal_water_tank`, `torpedo_trolley`, `seaplane_float_dolly`, `sign_board_*` (8 texts) | Apron handling gear, pipeline along the fuel dock spur, hillside water tanks, whitewashed site signboards |
| Interiors | `tatami_room_set`, `futon_tansu`, `mess_table_set`, `cookhouse_kamado`, `operating_table`, `stretcher_trestle`, `radio_set_table`, `wall_map_board`, `rifle_rack`, `hinomaru_wall_flag` | HQ radio rooms and map walls, hospital theatre, tunnel HQ rooms. `tatami_room_set` and `futon_tansu` are available for domestic upper floors but not placed yet |

`scripts/dressing_plots.py` lists the grass-free plots under the floor-bearing pieces (huts, dugouts,
bunkers). After moving any of them, paste the list printed by `build_greybox_map.py` into that file
and re-run `generate_terrain.py`; only `grass_mask.png` changes.

---

## 6. Custom Vehicles & Watercraft (`vehicles/*.vehicle.toml`)

Dublon Island ships **3 distinct `watercraft` boat classes** (plus an amphibious tractor and land vehicles), all data-driven via ETGold's `.vehicle.toml` buoyancy & seat/weapon schema (`docs/modding/world-authoring.md` §9):

| Vehicle | Class | Crew | Model Source | Seats, Turret & Handling Specs |
| --- | --- | ---: | --- | --- |
| `motor_dinghy` | `watercraft` | **2** | **New Blender `.glb` (LOD0/LOD1/wreck)** — compact wooden/ribbed WWII outboard motor dinghy (`~128 × 56 × 36 u`) with sealed raised floorboards and a stern outboard | **2 seats:** stern helmsman (`driver`, exposed) + bow passenger (`can_fire_personal_weapon = true`). Shallow draft, high speed (`~420 u/s`), tight turn rate, `120 HP` — ideal for fast covert/engineer flanking through shallow reefs & mangroves |
| `troop_launch` | `watercraft` | **6** | **New Blender `.glb` (LOD0/LOD1/wreck)** — open-well WWII wooden/steel naval squad carrier (`~288 × 96 × 64 u`, Daihatsu / LCVP silhouette, unarmed) | **6 seats:** stern helmsman (`driver`) + 5 infantry bench seats (`passenger`, `can_fire_personal_weapon = true` over low gunwales). `~340 u/s`, `260 HP` — dedicated fast squad ferry across Mwanon Bay |
| `gunboat_carrier` | `watercraft` | **6** | **New Blender `.glb` (LOD0/LOD1/wreck)** — armored 6-man assault carrier (`~336 × 108 × 80 u`) with an open aft helm and **front-mounted shielded bow gun turret** (`turret_bow` node) | **6 seats:** aft helmsman (`driver`) + **bow turret gunner (`gunner`, `weapon_slot = "top_mg"`, `±135°` forward yaw, `-15°..+45°` pitch, heavy shielded MG/autocannon)** + 4 center-well squad passengers (`can_fire_personal_weapon = true`). `~300 u/s`, `420 HP` — beachhead assault & fire-support boat |
| `amtrac_lvt` | `amphibious` | **6** | **New Blender `.glb` (LOD0/LOD1/wreck)** — boxy open-top tracked amphibious tractor inspired by LVT-2 / Ka-Mi | **6 seats:** driver, bow pintle MG gunner, 4 exposed infantry benches with personal weapons; drives on land (`~380 u/s`) & swims across Mwanon Bay (`~240 u/s`) |
| `light_car` | `wheeled` | **4** | Reuse `maps/ironvalley/vehicles/light_car` (optional tropical khaki/olive repaint) | **4 seats:** driver, front passenger, rear personal-weapon passenger, second rear passenger |
| `allied_tank` / `axis_tank` | `tracked` | 2–3 | Built-in ETGold `vehicle_role "tank"` initially (optional future Pacific Stuart / Type 97 Chi-Ha custom overrides) | Standard multi-crew tank |
| `allied_truck` / `axis_truck` | `wheeled` | 6 | Built-in ETGold `vehicle_role "transport_truck"` | Standard troop transport truck |

---

## 7. Recommended Production Roadmap (Phased Execution)

1. **Phase 0 — Real-Elevation Heightfield & Greybox Playtest (`pack.toml` + `EHF1` + TrenchBroom `.map`):**
   - Generate the `65,536 × 65,536` u (`4×4` @ `257²`) heightfield sculpted directly from Dublon's real eastern contour map (`05_dublon_topo_full_z15.jpg`) with Mwanon Bay, Kuchua Causeway, Seaplane ramps, and western Mt. Tonomwan rim.
   - Greybox all 3 assault stages, parallel `requires_objectives` gates, recapturable forward flags, 5 tunnel cutouts (`func_terrain_cutout`), all 7 dynamic trigger-graph events (flooding tunnel, bunker cave-ins, toppling radio mast, harbor boom, oil inferno), roads, docks, spawns, and `egw_win_objectives`; playtest pacing on foot, by vehicle, and by boat!
2. **Phase 1 — Core Architecture, Tunnels & Objectives:**
   - Author the 10 P1 landmark buildings (`ijn_hospital_ward`, `ijn_seaplane_hq`, `ijn_4th_fleet_hq`, `chuuk_civil_hospital`, `jp_navy_warehouse`, `jp_shop_house`, `oil_tank_10000t` intact+damaged, `gun_type89_127mm` + `aa_gun_revetment`, `ijn_pillbox`) + the 8-piece Modular Tunnel Kit + `kuchua_bridge_span` & `aa_fire_control` objectives.
3. **Phase 2 — Tropical Biome, Terrain Materials & Boats / Amphibious Vehicles:**
   - Author the 4 Pacific terrain PBR materials (`coral_sand`, `tropical_jungle`, `volcanic_basalt`, `laterite_mud`), 4 GPU grass layers, the 10-piece Micronesian foliage kit, the **3 `watercraft` boats** (`motor_dinghy`, `troop_launch`, `gunboat_carrier` with bow turret), and `amtrac_lvt` `.glb`/`.vehicle.toml` packages.
4. **Phase 3 — Dressing, 3D Skybox & Polish:**
   - Populate interior furniture, maritime pier props, `seaplane_wreck_jake`, ambient tropical surf/jungle/tunnel-drip `target_speaker` audio, and `[world.skybox_3d]` (Eten Island runway, Moen/Fefan islands, Mt. Tonomwan upper peak, and anchored/smoking Fourth Fleet silhouettes).
