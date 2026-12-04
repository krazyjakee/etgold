# Plan: Large-Scale Warfare — ETGold Native Server, Large Maps & Territory Modes

- **Status:** Draft (proposal, not scheduled). Decisions recorded in §13.
- **Date:** 2026-12-01 (updated 2026-12-02)
- **Issue:** epic #57; phases #47–#56, #58 (§11)
- **Scope:** new `etgold-server` crate + `etgold-ded` binary, `etgold-net` (new protocol profile),
  `etgold-physics` (collision backend and `bg_vmove` vehicle simulation), `etgold-modkit` (world
  compiler), `etgold-cgame` (modes/vehicles/HUD), `etgold-client` (world renderer, vehicles, LOD),
  a forked game module (C, separate repo), TrenchBroom game config.

---

## 1. Goals & Non-Goals

### Goals

1. **Large maps:** outdoor battlefields of roughly 2 × 2 km and up (about 79k id units per side
   at ET scale, where a standing player is 72 units tall).
2. **Many players:** 128 concurrent players (64 vs 64). This is both the target and the protocol
   ceiling.
3. **New objective modes:** team territory capture with a PlanetSide 2-style adjacency lattice,
   plus linear frontline and free-for-all conquest variants. Existing ET modes keep working.
4. **Older hardware:** large maps must stay playable on **2012-era hardware** (the `Low` tier,
   §6.1). This is a primary design constraint, not a polish item.
5. **Backwards compatibility on both sides:**
   - The ETGold client keeps working on every ET 2.60b and ET:Legacy server.
   - The ETGold server can run as a drop-in ET:Legacy-compatible server that accepts ET 2.60b,
     ET:Legacy and ETGold clients.
6. **A clear upgrade path for legacy players:** an ET:Legacy (or 2.60b) client that connects to
   an ETGold-only server gets an error dialog telling them to install ETGold.
7. **Drivable multi-crew vehicles:** Native maps support server-authoritative drivable vehicles,
   starting with a two-seat tank (driver/main gunner + top-mounted MG gunner) and a multi-seat
   transport truck (driver + passengers in the rear bed), proven first on an original **Tank
   Arena** test map (§7b).

### Non-Goals

- Changing ET's movement feel. `etgold-physics` stays an exact `bg_pmove` port; only the
  collision backend behind its traces grows, and drivable vehicles live in a separate
  deterministic `bg_vmove` module alongside `bg_pmove`.
- Altering or retiring the Protocol 84 wire format. `etgold-net` stays bit-exact with
  ET:Legacy for the existing profiles.
- Recreating any existing game's content (maps, art, names, UI). We borrow genre mechanics
  (sector capture, adjacency lattices), not assets or designs.
- Running closed-source mods (ETPro etc.) with extended limits. They keep working in Classic
  mode only.

---

## 2. Server Modes & Compatibility Matrix

An ETGold server always runs in exactly one of two modes, decided at map load:

| Mode | Wire | Limits | Maps | Game module | Who can join |
|---|---|---|---|---|---|
| **Classic** | Protocol 84 (`EtLegacy` profile) | Stock (64 clients, 1024 entities) | IBSP v47 | Any stock mod (`legacy`, …) | ET 2.60b, ET:Legacy, ETGold |
| **Native** | Protocol 84 handshake, then `EtGoldNative` profile | Extended (128 clients, 8192 entities) | ETGold World **or** IBSP v47 | ETGold game fork | ETGold only (legacy clients get the install dialog) |

A server enters Native mode if **any** of these is true for the current map: the map uses the
ETGold World format, the configured player or entity limits exceed the stock values, the map uses
drivable vehicles (§7b), or the gametype is one of the new modes in §7.

| Client ↓ / Server → | ET 2.60b / ET:Legacy server | ETGold Classic | ETGold Native |
|---|---|---|---|
| ET 2.60b / ET:Legacy client | unchanged | ✅ plays normally | ❌ install-ETGold dialog |
| ETGold client | ✅ (existing `Et260b` / `EtLegacy` profiles) | ✅ (`EtLegacy` profile + optional ETGold extras) | ✅ (`EtGoldNative` profile) |

**Mixed map rotations.** If a rotation switches from a Classic map to a Native map, connected
legacy clients are dropped with a reason (§3.4). `etgold-ded` logs a startup warning when a
rotation mixes modes, and server operators are advised to run separate Classic and Native
servers.

---

## 3. Client Identification & Legacy Rejection

### 3.1 Problem

The ETGold client deliberately identifies as ET:Legacy. `etVersion` is
`"ET Legacy v2.83.2 linux-x86_64"` (`crates/etgold-net/src/systeminfo.rs:22`) so that servers'
`Com_ParseUA` treats it as authentication-aware. The server therefore cannot tell ETGold apart
from ET:Legacy by `etVersion`.

### 3.2 Capability handshake (ships first, harmless to legacy servers)

- **Client → server:** the ETGold client adds an `etgold` userinfo key,
  `etgold\<semver> <capability-hex>`. One bit per capability: native profile, ETGold World,
  `.etgfx`, territory HUD, and so on.
  - ET:Legacy and 2.60b servers ignore unknown userinfo keys, so this is safe everywhere.
  - Keep it short: userinfo shares the 1024-byte `MAX_INFO_STRING` budget.
- **Server → client:** `infoResponse` and `statusResponse` carry `etgold_mode` (`classic` or
  `native`) and `etgold_min` (the minimum client version).
  - The ETGold server browser uses these for badges and to hide incompatible servers.
  - Native servers still answer as `protocol 84`, so they **stay visible in ET:Legacy server
    browsers and on the master servers.** That visibility is what sends legacy players to the
    install message.
- **Profile switch:** after the Protocol 84 `connect` → `connectResponse` exchange, a Native
  server tells the ETGold client to switch to `EtGoldNative` (via a systeminfo key or the first
  gamestate). Classic servers never send the switch.

### 3.3 Rejecting legacy clients at connect

The userinfo only arrives with `connect`, so rejection happens there. The server replies with an
out-of-band print using ET's dialog markup:

```
print\n[err_dialog]<message>\n
```

ET:Legacy's `CL_PrintPacket` (`src/client/cl_main.c`) turns `[err_dialog]` into
`Com_Error(ERR_DROP, …)`. The connection aborts and the message appears in the error dialog.

Constraints:

- **256 characters maximum**, because that's the space on the connection screen. Operators can
  override the text (`sv_etgoldRequiredMessage`). The default message (156 characters) is:

  ```
  This server runs ETGold large-battle mode and needs the free ETGold client. Download it at https://etgold.app - ETGold also plays on every ET:Legacy server.
  ```

- **ASCII only.** The 2.60b profile strips high-ASCII bytes, so the default uses a plain hyphen,
  not an em dash, and no colour codes. An operator override that goes over 256 characters or
  contains high-ASCII bytes is rejected at startup, and the server falls back to the default.

- **Never use `[err_update]`.** That markup triggers ET:Legacy's own auto-updater.
- **Never use `[err_prot]`.** It replaces our text with the generic protocol-mismatch message.
- **ET 2.60b** has the same `[err_dialog]` markup, so its behaviour should match. Verify this in
  the Phase 2 test matrix.

### 3.4 Dropping legacy clients on a mode change

When the next map is Native, legacy clients get a reliable `disconnect "<message>"` command
before the map change. Clients show it as *"Server disconnected - <message>"*. The text is the
same as §3.3.

---

## 4. Server Architecture

### 4.1 New crate: `etgold-server` + `etgold-ded`

- `etgold-server` is Bevy-free. It counts as a domain crate, so update the AGENTS.md crate list.
  It reuses `etgold-net` (server halves of the handshake, snapshot writer, netchan),
  `etgold-bsp`, `etgold-physics`, `etgold-vfs` and `etgold-cvar`.
- `etgold-ded` is the dedicated-server binary.
- **Game module hosting:**
  - Load the native game library (`qagame.mp.*`) and implement the engine side of the game ABI
    (`dllEntry` / `vmMain` plus about 100 engine calls: trace, link, PVS, configstrings, entity
    tokens, and so on).
  - Also implement ET:Legacy's engine extensions (`vm_ext.h`).
  - All FFI is `unsafe` and every block gets a `// SAFETY:` comment.
  - Game library crashes must not corrupt server state silently. Log them and shut down cleanly.
- **Robustness:** packets and client-supplied data are untrusted, the same as on the client
  today. No panics, bounded allocations everywhere.

### 4.2 Collision world abstraction

The game module never reads map files. It only asks the engine. Put one `CollisionWorld` trait
behind trace, point contents, link entity, PVS / `inPVS`, area-portal and areas-connected
queries, and inline-model (`*N`) lookups. It has two implementations:

1. **IBSP v47:** the existing `etgold-bsp` + `etgold-physics` code path. Classic mode and legacy
   maps.
2. **ETGold World** (§5): heightfield + convex brush hulls + inline models, with a BVH/grid
   broadphase instead of a BSP tree.

`bg_pmove` stays bit-identical. Only the trace backend differs. The client's prediction uses the
same trait, so prediction matches the server.

### 4.3 Native protocol profile: `ProtocolProfile::EtGoldNative`

A new variant next to `Et260b` and `EtLegacy` in `crates/etgold-net/src/protocol.rs`. The
existing profiles stay bit-exact. Native changes:

| Area | Classic | Native |
|---|---|---|
| Entity number bits | 10 (1024) | 13 (8192) |
| Clients | 64 | 128 |
| Client masks | 64-bit | variable-length bitsets |
| Entity selection | everything in PVS | spatial-grid **interest management** with line-of-sight filtering for enemies (§10.2) |
| Update rate | every entity, every snapshot | **priority accumulator**: near/threat every snapshot, far at 2–5 Hz |
| Position encoding | full float (or 13-bit int) | float near the player, coarse quantisation for distant entities |
| Packet budget | `rate` cvar | per-client byte budget filled in priority order, aiming for one MTU-sized packet per snapshot |

Keep Huffman coding, delta compression, XOR scrambling and reliable-command semantics. Only the
limits and the choice of which entities to send change.

#### 4.3.1 Tick rate (decided)

| Setting | Native value | Why |
|---|---|---|
| Server frame (`sv_fps`) | **20 Hz (50 ms), fixed** | ET's game code (think timers, scripts, antilag history) is tuned and tested at 20 Hz. At 128 players it keeps server CPU and upload bandwidth roughly half what 40 Hz would need, and `Low`-tier clients process half as many snapshots. |
| Snapshot rate | 20 Hz for high-priority entities; 2–5 Hz for distant entities (§4.3) | Interpolation hides 50 ms; the priority accumulator spends bandwidth where it matters. |
| Movement physics | **`pmove_fixed 1`, `pmove_msec 8`** (125 Hz steps), forced in Native mode | Makes movement (jump height, strafe speed) independent of frame rate, so a `Low`-tier machine at 50 FPS moves exactly like a 240 FPS machine. Normal ET at `pmove_fixed 0` ties these to `com_maxfps`. `etgold-physics` already implements `pmove_fixed`. |
| Hit registration | ET:Legacy antilag (server-side rewind) | Unchanged; compensates for the 50 ms snapshot interval and latency. |

Revisit only if Phase 3 load tests show hit-registration complaints that rewind can't fix. The
fallback is a 40 Hz snapshot rate for nearby entities with server frames staying at 20 Hz.

### 4.4 Game module: the ETGold game fork

- Fork ET:Legacy's `legacy` mod. ET:Legacy is GPLv3 and ETGold is `GPL-3.0-or-later`, so the
  licenses are compatible. It lives in a separate repo because it is C.
- Raise the compile-time limits (`MAX_CLIENTS`, `MAX_GENTITIES`, client bitmasks, fireteam
  sizes). The game module and engine share entity structs by layout, so both sides must match.
- Add the new gametypes (§7) and drivable multi-crew vehicles (§7b). Stock ET modes (Objective,
  Stopwatch, Campaign, LMS) keep working unchanged.
- Classic mode continues to run any unmodified stock mod.

---

## 5. ETGold World Format

### 5.1 Packaging

Still pk3 (zip). The map manifest `maps/<name>.egw` is a versioned text format with a bounded
parser and hard limits on every count and size. It references:

| Content | Format | Notes |
|---|---|---|
| Terrain | 16-bit heightfield tiles + material splat masks | Tiled so it can stream; LOD rendering (§6) |
| Static geometry | glTF 2.0 instances with LOD chains | Reuses the bounded GLB reader (`crates/etgold-models/src/glb.rs`) |
| Collision | `col_*` hull nodes compiled to convex brushes (implemented, §5.3) | Existing brush trace code keeps working |
| Inline models (`*N`) | Brush or glTF sub-models | **Required:** ET doors, bridges, constructibles and destructibles depend on them |
| Entities | ET entity string | Map scripts (`.script`) work unchanged |
| Interiors | Portal areas + optional embedded IBSP v47 prefabs | Lets Radiant/TrenchBroom brushwork be reused |
| Lighting | Sun + baked probe volume (a generalised lightgrid) + optional interior lightmaps | No terrain-wide lightmaps |
| Materials | Q3 shaders + KTX2 (BC7 / ASTC / Basis) with TGA/PNG/JPG fallback | |
| Navigation | Generated navmesh | For bots |
| Territories | Region volumes + adjacency graph (§7) | |
| Command map | Image + world-to-map transform | |

### 5.2 Limits

- Hard coordinate bound of **±65,536** on every axis. Recommend that maps stay within **±40k**.
  f32 precision at 40k is about 0.004 units.
- Every count (tiles, instances, hulls, brushes, entities, territories) has a documented cap
  that the compiler and runtime both enforce. Untrusted maps must never panic or run out of
  memory.

### 5.3 Toolchain

- **Compiler:** a world compiler in `etgold-modkit` (the q3map2 equivalent). It takes a
  TrenchBroom `.map`, heightfield sources and glTF props, and produces the `.egw` manifest and
  its assets.
- **Editor (TrenchBroom).** TrenchBroom has no plugin API, so the plan is:
  1. **Phase 1, no fork:** ship an **ETGold** `GameConfig.cfg` (Quake 3 map format, pk3 packages,
     FGD definitions for the new entities). TrenchBroom's Assimp loader already shows glTF props
     on point entities, and `softMapBounds` already covers ±65,536. Terrain is authored
     externally (Gaea, World Machine, Blender). The compiler emits a preview glTF so the terrain
     shows up in TrenchBroom.
  2. **Phase 2, fork (GPL-3.0, compatible):** fork only when terrain editing or large-world
     editor performance becomes the bottleneck. Candidate features: heightfield sculpt and paint,
     region-based editing and loading, and an instance placement brush.
- **Prop collision (`col_*` nodes, implemented #84):** any glTF node whose name starts with
  `col_` (case-insensitive) is collision-only. The client never draws it. At compile time
  (`crates/etgold-modkit/src/prop_collision.rs`) each of its triangle primitives becomes one
  convex `CONTENTS_SOLID` brush. The brush is the convex hull of the primitive's vertices, or an
  oriented box for pieces with more than 64 vertices or 40 faces. It is transformed by the node
  transform and the instance origin, angles and scale, and gets outward planes and axial bevels.
  Every face carries `SURF_NODRAW`. An optional keyword after the prefix sets the surface:
  `col_wood_*`, `col_metal_*`, `col_glass_*`, `col_grass_*`, `col_gravel_*`, `col_snow_*`,
  `col_roof_*`, `col_rubble_*`, `col_ladder_*` (climbable) or `col_slick_*`. Flat, non-finite or
  oversized pieces are skipped with a warning. Models are found through
  `WorldCompileInput::model_sources` (in-memory) and `model_search_dirs` (on disk). Pair every
  solid render piece with a `col_` piece. Leave doorways and windows open in both.

---

## 6. Performance on Older Hardware

### 6.1 Targets (decided: `Low` = 2012 hardware)

| Tier (`HardwareTier`, `crates/etgold-client/src/hardware_profile.rs`) | Reference hardware | Target on a 128-player Native map |
|---|---|---|
| `Low` | **2012:** GeForce GTX 650 1 GB (Kepler, Sept 2012) or Radeon HD 7750 1 GB (GCN 1.0, Feb 2012); Core i3-3220 (Ivy Bridge, 2 cores / 4 threads); 4 GB RAM; 64-bit Windows 10+ or Linux | 60 FPS average, 1% lows ≥ 40 FPS at 1280×720; ≤ 1 GB VRAM; ≤ 2.5 GB process RAM |
| `Mid` | ~2016–2018 mainstream discrete GPU (GTX 1060 / RX 580 class), 4+ cores, 8 GB RAM | 60 FPS at 1080p |
| `High` | current hardware | 144 FPS at 1080p / 60 at 1440p+, full effects |
| `Software` | no usable GPU (software rasteriser such as lavapipe or WARP) | Classic maps only; Native maps warn before joining |

The first-run auto-config that already exists picks the tier. Native maps add per-tier settings
on top of the existing visual presets. Because Native mode forces `pmove_fixed` (§4.3.1), a
lower frame rate never changes how a player moves.

### 6.1.1 What the 2012 baseline means

The baseline is **the first GPUs with a first-class wgpu backend** (Vulkan, DirectX 12 or
Metal). This is the oldest hardware the current renderer supports **with no renderer changes**:
compute shaders (`bevy_hanabi` particles, SSAO) and storage buffers are available, so every
feature runs as it does today. There is no GL 3.3 path and no compute fallback.

| Hardware | Backend | Supported? |
|---|---|---|
| GeForce 600 series and newer (Kepler, 2012) | Vulkan (Windows, Linux) | ✅ |
| Radeon HD 7000 series and newer (GCN 1.0, 2012) | Vulkan (Windows, Linux/RADV) | ✅ |
| Intel Haswell (2013) and newer integrated | DX12 (Windows 10+); Vulkan on Linux | ✅ |
| Intel Ivy Bridge HD 4000 (2012) | No Vulkan or DX12 on Windows; incomplete Vulkan (`hasvk`) on Linux | ❌ unsupported (may work on Linux, best effort) |
| Macs that support Metal (2012 and newer) | Metal | ✅ |
| Older GPUs (GeForce 400/500, Radeon HD 5000/6000, anything DX10/DX9) | OpenGL only | ❌ |

Players on older hardware keep playing with ET:Legacy on Classic servers, which the
backwards-compatibility guarantees in §8 protect.

Other requirements:

- **OS:** 64-bit Windows 10+ (Rust and Bevy minimum), 64-bit Linux, or macOS on Metal hardware.
- **CPU:** release builds stay on the baseline `x86-64` target (today there are no `target-cpu`
  flags). Going up to `x86-64-v2` (SSE4.2/POPCNT) is safe for 2012 CPUs, but never AVX2:
  Ivy Bridge and Piledriver don't have it. CI should check this.
- **Two cores / four threads:** Bevy's multithreaded schedule must still hit frame-time
  targets on a 2C/4T CPU. Heavy work (map loading, tile streaming, texture transcoding) stays
  off the main thread.
- **Texture formats:** every 2012 baseline GPU supports BC7, so KTX2 uses BC7 for colour and
  BC5 for normals on every tier. Budgets are sized for 1 GB of VRAM on `Low`.

### 6.1.2 Unsupported GPUs: a clear message, not a crash

Compute fallbacks are **not** a requirement. The client must still degrade gracefully (AGENTS.md
robustness rule) on hardware below the baseline:

- **Primary backends only:** request only Vulkan, DX12 and Metal from wgpu, so the GL backend is
  never picked by accident on old hardware.
- **Startup adapter check:** if no primary-backend adapter exists, or the adapter lacks compute
  shaders, show a dialog and exit cleanly. Proposed wording: *"ETGold needs a graphics card with
  Vulkan, DirectX 12 or Metal support (roughly 2012 or newer). Your system was not detected as
  compatible."* Log the adapter details through `tracing`.
- Today `bevy_hanabi` is added unconditionally (`crates/etgold-client/src/vfx/mod.rs:297`) and
  would fail on a GPU without compute. The startup check makes that path unreachable.

### 6.2 Techniques

- **Terrain:** CDLOD / geoclipmap rendering with a per-tier maximum resolution, and tiles that
  stream from disk.
- **Static geometry:**
  - GPU instancing for repeated props.
  - LOD chains.
  - **HLOD clusters** for distant buildings and impostor billboards for distant props and trees.
  - GPU occlusion culling where the adapter supports it, with a fallback to portal-area and
    frustum culling on CPU.
  - Switch distances (CDLOD base / HLOD / impostor): `High` 3072 / 14 336 / 14 000, `Mid`
    2560 / 10 240 / 10 000, `Low` 1024 / 4096 / 5120 units. Every switch has a hysteresis
    deadband and LOD / impostor hand-overs dither on the GPU (`VisibilityRange`).
    `r_lodDistanceScale` (`0.25`–`4`, default `1`) multiplies the switch distances and each
    prop's own `lod_models` distances (GPU dither bands pick it up on the next map load); it
    never changes cull or occluder distances.
- **Characters:**
  - MDM LOD (already supported).
  - Animation LOD: fewer skeletal updates with distance, frozen poses beyond a cutoff.
  - Far-player impostors on `Low`.
- **Lighting and shadows:**
  - `Low`: probe-volume lighting plus one shadow cascade or blob shadows.
  - `High`: cascaded sun shadows and the full effect stack. On `.egw` worlds High / Ultra
    shadow quality uses 4 cascades over 8192 / 10 240 units (stock BSP maps keep 3 cascades
    over 4096 / 3072 units); `r_shadowDistance` overrides the reach (`0` = automatic).
- **Textures:** KTX2 with mipmaps, a VRAM budget per tier, and a mip bias for distant terrain
  tiles.
- **Effects:** particle and decal budgets per tier (`bevy_hanabi`, `.etgfx`).
- **CPU:**
  - The client only interpolates and animates entities it was sent. Interest management (§4.3)
    therefore cuts client CPU as well as bandwidth.
  - Entity processing is distance-tiered.
- **Fairness rule:** low settings must never reveal more than high settings. Geometry tagged as
  *gameplay occluder* (sight-blocking foliage, smoke, terrain) renders up to the same server-set
  minimum distance on every tier. Only cosmetic detail scales by tier. The server enforces a
  minimum view distance and fog through systeminfo.

### 6.3 Measuring

Headless runs can't measure GPU time or FPS. Phase 6 therefore needs:

1. A recorded 128-player demo on a reference Native map, with `timedemo`-style playback
   reporting frame-time percentiles.
2. A real `Low`-tier reference machine (GTX 650 or HD 7750 + Core i3-3220, §6.1) used as a
   release gate for every Native-mode release, not only at the end of Phase 6.
3. A server-side load test: a headless swarm of `etgold-net` clients (no rendering) that plays
   scripted inputs to fill all 128 slots. ET:Legacy's bot server is unreliable for this today.

---

## 7. Objective Modes

### 7.1 Existing modes (Classic and Native)

Objective, Stopwatch, Campaign and LMS stay unchanged. Large Native maps can still use
script-driven objective play.

### 7.2 One territory system, three presets

The new modes are all one system, a **territory graph**: regions (nodes) joined by links
(edges). A team can only start capturing a region that **links to one it already holds**.

| Preset | Graph shape | Gameplay |
|---|---|---|
| **Territory** (lattice) | General graph laid out by the map author | PlanetSide 2-style. Regions have one or more capture points. A team can only attack along the lattice from its HQ region. |
| **Frontline** | Path graph (a line of sectors) | Only the sector at the current front can be captured. Pushes move the front line. |
| **Conquest** | Fully connected | Any point can be captured at any time. |

Shared rules, configured per map and per server:

- **Capture rate** scales with the difference in attacker and defender numbers inside the point
  volume, up to a cap. When the numbers are equal, progress stops.
  Only living, non-idle players count (a player is idle after N seconds with no input), so
  AFK or alt-account players can't farm captures.
- **Regions with several points:** owning most of the points flips the region.
- **Cut-off rule (Territory preset):** regions no longer connected to their team's HQ lose
  spawning and resupply until they reconnect.
- **Spawns:** spawn points belong to regions, so owned regions provide spawns. Forward spawns
  reuse ET's engineer **constructible** mechanic, building a command-post-style spawn structure.
- **Win conditions:** hold a percentage of regions for a set time, reduce the enemy to its HQ,
  or have the higher score at the time limit.
- **Squads:** ET fireteams get larger and more numerous in Native mode. A squad leader can place
  a rally point (a constructible).

### 7.3 Implementation

- **Game fork:** territory state machine, capture logic and spawn rules. New gametype numbers
  continue after the existing ones.
- **Authoring (TrenchBroom FGD):**
  - `territory_region`: a brush volume with a name, an ID and an HQ flag.
  - `territory_link`: connects two region IDs.
  - `territory_capture_point`: a brush volume plus a model.
  - `team_hq`: marks a team's starting region.
- **Networking:**
  - Region ownership and the graph go in configstrings, which only change on events, from a
    reserved index range.
  - Capture progress is sent as a time-based field on the capture-point entity, so the server
    doesn't send a stream of progress updates.
- **Client (`etgold-cgame` + `etgold-client`):**
  - A territory overlay on the command map with links, ownership, active fights and cut-off
    regions.
  - A HUD capture bar.
  - Event announcements.
- **Bots:** Omni-bot goal types for capture and defend come later. They are not needed for the
  first playable build.
- **Legacy clients:** never see these modes, because they're Native-only and rejected per §3.

---

## 7b. Drivable Vehicles & First Test Map (Tank Arena)

### 7b.1 First Test Map: Tank Arena

The first original ETGold World (`.egw`) test map is a **Tank Arena** with drivable vehicles rather
than a bare terrain blockout:

- **Layout:** an open outdoor arena/bowl with rolling heightfield terrain, vehicle lanes,
  hull-down ridges, ramps, cover structures and opposing motor pools.
- **Role in the phased rollout:**
  - **Phase 4 (#52):** validates the `.egw` terrain heightfield, convex brush hulls, glTF props,
    TrenchBroom FGD and server/client `CollisionWorld` parity on the arena map geometry.
  - **Phase 4b (#58):** populates the arena with drivable tanks and transport trucks to prove
    multi-crew vehicle physics, turret/seat replication, combat and troop transport end to end
    before scaling up to 128-player Territory maps.
- **Assets:** all arena geometry and vehicle models are original content (§9; no copyrighted ET
  assets).

### 7b.2 Initial Vehicle Archetypes (Native-only)

| Vehicle | Seats | Seat roles | Controls & weapons |
|---|---|---|---|
| **Tank** | 2 | **Driver / Main Gunner** (seat 0); **Top Gunner** (seat 1) | Seat 0 drives the tracked hull (throttle, reverse, steer/pivot), aims the main turret and fires the main cannon (armour/splash damage, reload timer). Seat 1 mans the top-mounted machine gun on the turret roof with independent yaw/pitch and heat/ammo management, exposed to enemy small-arms fire. |
| **Transport Truck** | 1 driver + multiple rear-bed passengers (e.g. 6–8, configurable per vehicle def) | **Driver** (seat 0); **Passengers** (seats 1..N in the open rear bed) | Seat 0 drives the wheeled chassis (throttle, brake, steering with turning radius). Passengers sit in the back, move with the truck, can look around and fire personal weapons (or bail out at any time) and remain targetable in the open bed. |

### 7b.3 Seats, Physics, Networking & Client

- **Shared seat system:** Every vehicle is a server-authoritative entity with a fixed list of typed
  seats (`driver`, `gunner`, `passenger`), each bound to a named model attachment bone/tag for
  camera, player pose and weapon muzzle. Players enter and exit with `+activate` (using exit
  clearance traces so they never clip into terrain or walls) and can switch to an open seat while
  inside.
- **Deterministic vehicle physics (`bg_vmove`):** A dedicated `bg_vmove` module in `etgold-physics`
  (separate from `bg_pmove`, which stays bit-identical for infantry) runs at the same fixed
  `pmove_msec 8` step against `CollisionWorld` (§4.2) on both server and client, giving drivers
  client-predicted steering and terrain contact without rubber-banding. Handling is grounded
  arcade-tactile (hull box sweeps and suspension rays over heightfield slopes and brushes; tracked
  pivot vs wheeled steering) — never a generic third-party physics engine.
- **Networking (`ProtocolProfile::EtGoldNative`):**
  - Vehicle entities replicate hull origin, orientation (pitch/yaw/roll), velocity, health/damage
    state, turret angles and seat-occupant mapping.
  - Seated players' `playerState` references `vehicleEnt` + `seatIndex`; world transforms derive
    from the vehicle's seat tag on both server (hitboxes, antilag rewind) and client (rendering,
    camera), avoiding passenger drift or jitter.
  - **Interest management & anti-cheat (§10.2):** Enemy vehicles use the same line-of-sight
    filtering as infantry (padded vehicle bounds). When a vehicle is visible, exposed occupants
    (tank top gunner, truck bed passengers) are always included in the snapshot so they can be seen
    and shot. Out-of-sight engine and cannon audio carries coarse quantised positions.
- **Authoring & client (`etgold-cgame` + `etgold-client`):**
  - TrenchBroom FGD entity `vehicle_spawn` (vehicle type, team/neutral ownership, respawn timer,
    initial yaw).
  - glTF 2.0 vehicle models with named hierarchy nodes (hull, wheels/treads, main turret, barrel,
    top MG mount, seat tags) and LOD chains budgeted for the 2012 `Low` tier (§6.2).
  - Vehicle HUD showing seat occupancy, hull health, cannon reload / MG heat and speed.
  - Engineers can repair damaged vehicles with the pliers/wrench; destroyed vehicles leave a short
    wreck before respawning at their `vehicle_spawn`.

---

## 8. Backwards-Compatibility Guarantees (Release Gates)

Every phase must keep these passing:

1. The ETGold client connects to and plays on stock ET 2.60b and ET:Legacy servers, including
   pure servers and downloads.
2. ETGold Classic servers accept ET 2.60b, ET:Legacy and ETGold clients and run stock mods, with
   matching `sv_pure` checksums, downloads, rcon and master heartbeats.
3. ET:Legacy and 2.60b clients that join a Native server see the §3.3 dialog, both from the
   server browser and from `/connect`.
4. The existing `Et260b` and `EtLegacy` wire profiles stay bit-exact. The native profile is
   additive.
5. Legacy IBSP maps render and play the same as before on both clients.

---

## 9. Licensing & Content

- ET:Legacy (GPLv3), TrenchBroom (GPL-3.0) and ETGold (`GPL-3.0-or-later`) are compatible
  licenses for both the game fork and a TrenchBroom fork.
- Sample maps and assets must be original. Never commit ET's copyrighted assets (see AGENTS.md).

---

## 10. Anti-Cheat

### 10.1 Principles

- **Server-side only.** ETGold is GPL and open source, so anyone can build a client without a
  client-side check. Kernel-level anti-cheat (EasyAntiCheat, BattlEye) is ruled out. Linking a
  proprietary module into the GPL client conflicts with the license, and it would cut out Linux
  players.
- **No login requirement.** Native servers never require an account. ET:Legacy central
  authentication (`crates/etgold-net/src/auth.rs`) stays optional. Servers may show a verified
  badge or use login for admin roles, but anonymous players get exactly the same gameplay and
  access.
- **Honest-configuration checks only.** ET:Legacy cvar restrictions (`CS_SVCVAR`,
  `crates/etgold-cvar/src/svcvar.rs`) stay to catch misconfiguration. They are not treated as
  security, because a modified client can ignore them.
- **Detection flags; humans decide.** Automatic actions are limited to hard protocol violations
  (§10.3). Statistical signals only flag players for admin review.

### 10.2 Hide what the client shouldn't know (anti-wallhack / anti-ESP)

On an open 2 km map, Quake 3's PVS would send all 128 players to every client, which makes
wallhacks and radar cheats trivial. Native interest management (§4.3) therefore also filters by
**line of sight**:

- **Enemy players** are only sent when they could be visible to the client. The check uses
  traces against terrain, buildings and occluder-tagged foliage, and is conservative: padded
  bounds plus an allowance for latency and peeking, so players never pop into view late. Allies
  are always sent.
- **Sounds** (footsteps, gunfire, vehicles) carry coarse, quantised positions for entities that
  are out of sight. They are enough to locate a sound, not to aim at it.
- **Minimap and territory map** only show enemies a teammate has spotted.
- **Out-of-sight state** (health, weapon, class) is never sent for hidden enemies.
- **Budget:** visibility traces run on the server worker threads alongside parallel player
  movement. The Phase 3 load test must show it fits the 50 ms tick with 128 players.

The §6.2 fairness rule (server-set fog, view distance and occluder geometry) is the honest-client
half of the same rule. Line-of-sight filtering is what actually enforces it against modified
clients.

### 10.3 Authoritative simulation & protocol checks

- The server stays authoritative for movement (`pmove_fixed`), hits (lag-compensated rewind),
  ammo, spread, cooldowns, spawns and captures. Client values are only ever predictions.
- **Timing:** reject commands whose timestamps run faster than real time (speedhack), smooth out
  bursts after a stall (ET-style antiwarp), and cap the command rate per client.
- **Lag compensation:** cap the rewind window so deliberately faked lag can't stretch it.
- **Hard violations** (malformed commands, impossible command timing, out-of-range values)
  drop the client and log the reason. These are the only automatic actions.

### 10.4 Server-side detection (flag for review)

The server knows when each enemy became visible to each player, so it can measure:

- Reaction time from becoming visible to firing, and from becoming visible to aiming at the
  target.
- Aim snaps: angle change per command just before hits.
- Hit and headshot rates against a player's own history and the server's average.
- Attempts to aim at or shoot through cover at players the shooter couldn't see. Line-of-sight
  filtering makes this a strong signal: an honest client was never told where those players
  were.

Signals add up to a per-player suspicion score shown to admins. They never auto-ban.

### 10.5 Review & enforcement without accounts

- **Rolling server demo buffer** (the last few minutes, all players). A player report or an
  admin flag saves a clip covering the incident.
- **Admin tools:** spectate any player's first-person view, view flagged players with their
  saved clips, and vote-kick thresholds that scale with player count.
- **Ban identity without login:** the server-side player fingerprint (§10.5.1). Players who
  log in can also be banned by account.
- **Shared ban lists:** optional and server-to-server, with evidence clips attached so other
  operators can verify. Fingerprints are shared only as keyed hashes (§10.5.2).

#### 10.5.1 Server-side player fingerprint

The server builds the fingerprint itself from what it observes, the way Cloudflare
fingerprints TLS handshakes and request behaviour, instead of trusting a client-supplied ID.
The ET GUID (from `etkey`) becomes one weak input: a cheater can delete or regenerate it in
seconds.

| Signal group | Examples | How hard it is to change |
|---|---|---|
| **Network** | IP address, /24 (IPv4) or /48 (IPv6) prefix, ASN | Easy with a VPN, but VPN and hosting ASNs are themselves a signal |
| **Handshake** (a JA3-style hash) | Userinfo key order and value formatting, `etgold` version and capability bits, client version string, connect-sequence timing, packet sizes | Low effort for a modified client, but it catches lazy evasion and modified builds that differ from release builds |
| **Clock skew** | The drift rate of the client's clock against the server's clock, measured in ppm from command timestamps over several minutes | **Hard.** It comes from the machine's crystal oscillator and is stable per device (published clock-skew fingerprinting research) |
| **Input signature** | Smallest yaw/pitch step (sensitivity × mouse resolution, visible as the common divisor of 16-bit angle deltas), command-interval distribution (frame rate and `cl_maxpackets`), movement habits | **Hard** to fake without changing how the player actually plays |
| **Identity hints** | ET GUID, current and previous names, optional auth account | Easy; weak signals only |

- **Matching:** a weighted similarity score, not an exact hash. A returning player is
  recognised even if some signals changed (new IP, new GUID).
- **Confidence levels:**
  - Below the operator's threshold → nothing.
  - Possible match to a banned player → flag for admin review with the match breakdown.
  - High-confidence match (several hard signals agree) → the operator chooses whether to
    auto-kick. The default is flag only, in line with "detection flags; humans decide" (§10.1).
- **False positives:** households, LAN events and carrier-grade NAT share IPs, and default
  configs share handshakes. Network and handshake signals alone never reach high confidence;
  a high-confidence match needs at least one hard signal (clock skew or input signature).
- **Validation needed (Phase 6b):** clock-skew measurement has to survive the client's own
  time-sync corrections, and the input-signature divisor breaks under mouse smoothing or
  acceleration. Both need measuring across the load-test swarm and real players before they get
  weight.

#### 10.5.2 Privacy

- Signals are kept **per server**, retained for a limited period (default 90 days, configurable;
  ban records keep their fingerprint until the ban expires), and are not used for anything except
  security and ban enforcement.
- Raw signals never leave the server. Shared ban lists only contain **keyed hashes** of
  quantised signal values. The key is shared among the operators in a list, so matching works
  across those servers but the hashes mean nothing outside the list.
- No hardware enumeration and no client-side probing: the fingerprint uses only what the server
  already receives. A client-reported hardware ID would be spoofable anyway and is more
  invasive.
- ETGold's documentation and the server's info page say that servers collect these signals and
  why. Operators under GDPR or similar laws remain responsible for their own legal basis, which
  is typically legitimate interest in fraud and abuse prevention.

### 10.6 Protecting players from malicious servers

- ETGold never runs code a server sends. Original ET clients can download a mod's compiled game
  code from a server, a known remote-code-execution path. ETGold's game code is built in, so
  server-provided content (`.egw`, `.etgfx`, shaders, scripts) must stay **data-only**. It is
  parsed by bounded loaders and never interpreted as code on the client.
- The load-test swarm (§6.3) is effectively a bot framework. Keep it out of release builds.

---

## 11. Phases

| # | Phase | Deliverable | Exit criteria |
|---|---|---|---|
| 0b | **Minimum-spec gate** (parallel with 0–2) | Primary-backends-only wgpu setup, startup adapter check and unsupported-GPU dialog (§6.1.2); 2012 reference machine bought | Below-baseline machines get the dialog instead of a crash; Classic-map FPS on the reference machine recorded as a baseline |
| 0 | **Handshake** | `etgold` userinfo key; `etgold_mode` / `etgold_min` in server info; browser badges | No change in behaviour on ET:Legacy or 2.60b servers |
| 1 | **Classic dedicated server** | `etgold-server` + `etgold-ded`, Protocol 84, game ABI host, IBSP collision | Stock `legacy` mod runs a full campaign with 2.60b, ET:Legacy and ETGold clients; release gate §8.2 |
| 2 | **Legacy rejection** | Native-mode gating, `[err_dialog]` reject, `disconnect` on mode change | §8.3 verified with ET:Legacy and 2.60b clients |
| 3 | **Native profile + limits** | `EtGoldNative`, game fork with raised limits, line-of-sight interest management (§10.2), priority/budget, command timing checks (§10.3), load-test swarm | 128 swarm clients on an existing large map; bandwidth and server tick (including visibility traces) within budget; hidden enemies never appear in client snapshots |
| 4 | **ETGold World** (#52) | `.egw` format, world compiler, `CollisionWorld`, terrain/instance/HLOD renderer, TrenchBroom game config, Tank Arena map geometry | Tank Arena terrain/arena plays end to end on foot, and client prediction matches the server |
| 4b | **Drivable vehicles & Tank Arena** (#58, after 4; parallel with 5) | `bg_vmove` vehicle physics, shared seat system, 2-seat tank (driver + main gun, top MG gunner), multi-seat transport truck (driver + rear-bed passengers), vehicle HUD/models, playable Tank Arena (§7b) | Human testers and swarm drive, crew and fight in tanks and transport trucks on Tank Arena with matching client prediction and server authority |
| 5 | **Territory modes** (#53) | Territory / Frontline / Conquest, spawns, squads, command-map overlay, HUD | Full round of each preset with the swarm and human testers |
| 6 | **Low-end performance pass** | Tier settings, impostors, animation LOD, fairness occluders, 1 GB VRAM texture budget, timedemo benchmark | §6.1 targets met on the reference 2012 `Low` machine |
| 6b | **Detection & review tooling** (parallel with 5–6) | Suspicion signals (§10.4), rolling demo buffer, report clips, admin spectate, server-side fingerprint + validation of clock-skew and input signals (§10.5) | Seeded cheating bots in the swarm get flagged with clips; no flags on honest swarm runs; a seeded "banned" player who rejoins with a new GUID and IP is matched |
| 7 | **Public test** | Original showcase map, operator docs (Classic vs Native), https://etgold.app download page live and linked from the install message | Community playtest at 128 players |

Phases 0–2 are useful on their own: a Rust ET:Legacy-compatible server, plus a funnel that sends
legacy players to ETGold. Later phases build on them.

---

## 12. Risks & Open Questions

- **Game ABI fidelity:** mods may depend on undocumented `etlded` behaviour. Mitigation: run the
  stock `legacy` mod plus at least one other open-source mod in the Phase 1 test matrix.
- **Load testing at scale:** needs the headless client swarm, because the bot server is
  unreliable today.
- **Fairness against performance:** the occluder rule (§6.2) has to hold even on `Low`. That
  could limit how far `Low` can be reduced.
- **Bot support on new maps:** navmesh generation and Omni-bot goal integration are
  unscheduled.
- **Vehicle physics & seat-parented antilag:** keeping `bg_vmove` deterministic across client
  prediction and server authority on heightfield slopes, and rewinding seat-parented occupant
  hitboxes (top gunner, truck passengers) accurately during lag-compensated hit checks, will need
  careful testing in Phase 4b.
- **2012 `Low` target:** low renderer risk, since Kepler/GCN 1.0 have first-class Vulkan
  backends. The risk is performance: 128 players on a 2 km map on a 1 GB GPU and a 2C/4T CPU.
  The reference machine is a release gate from Phase 0b onward, so regressions show up early.
- **Ageing drivers:** Kepler is on NVIDIA's legacy 470 driver branch and GCN 1.0 on AMD's legacy
  Windows drivers. On Windows, wgpu or Bevy upgrades could expose driver bugs that no one will
  fix. Linux (Mesa/RADV, and NVIDIA 470) is the fallback path.
- **To decide:**
  - Whether Classic servers advertise ETGold extras.
  - Whether the game fork repo lives under the same GitHub organisation.
  - Whether truck rear-bed passengers can fire all personal weapons or only small arms (excluding
    panzerfaust/mortar), and whether drivers use first-person only or an optional third-person view.
- **To verify:**
  - ET 2.60b `[err_dialog]` handling (§3.3).
  - How the ET:Legacy server browser shows servers that advertise `etgold_mode`.
  - That the full feature set (`bevy_hanabi`, SSAO, bindless materials) runs on Kepler with
    NVIDIA's 470 legacy driver and on GCN 1.0 with AMD's legacy driver (§6.1.1).

---

## 13. Decisions Log

| Date | Decision | Details |
|---|---|---|
| 2026-12-01 | Install URL is **https://etgold.app** | Default rejection message in §3.3 (156 characters, ASCII only). |
| 2026-12-01 | **128 players** | Both the target and the Native protocol ceiling (§1, §4.3). |
| 2026-12-01 | **Tick rate:** 20 Hz server frames, 20 Hz priority snapshots, forced `pmove_fixed 1` / `pmove_msec 8` | Rationale in §4.3.1. |
| 2026-12-01 | ~~`Low` tier = 2006 hardware~~ | Superseded the same day. Reaching 2006 needed a GL 3.3 path plus CPU fallbacks for compute features. |
| 2026-12-01 | **`Low` tier = 2012 hardware; no compute fallbacks** | First GPUs with first-class wgpu backends (Kepler, GCN 1.0, Haswell iGPU on DX12). No renderer changes needed. Older GPUs get a clear unsupported-GPU dialog and can use ET:Legacy on Classic servers (§6.1.1, §6.1.2). |
| 2026-12-01 | **Anti-cheat is server-side only; login never required** | Line-of-sight interest management, authoritative checks, flag-for-review detection, replay tooling and layered bans without accounts (§10). |
| 2026-12-01 | **Bans use a server-side player fingerprint, not the ET GUID** | Cloudflare-style passive fingerprint (network, handshake, clock skew, input signature) with weighted matching; the GUID is a weak input only. Flag-by-default, keyed-hash sharing, 90-day retention (§10.5.1, §10.5.2). |
| 2026-12-02 | **First test map is a Tank Arena with drivable multi-crew vehicles** | Native-only drivable vehicles via deterministic `bg_vmove` and a shared seat system: a 2-seat tank (driver + main cannon, top-mounted MG gunner) and a multi-seat transport truck (driver + rear-bed passengers), proven first on an original Tank Arena `.egw` map (§7b, Phase 4b #58). |
