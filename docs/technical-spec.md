# ETGold — Technical Specification

## 1. Overview & Primary Target

ETGold is a **Rust + Bevy 0.20** client for **Wolfenstein: Enemy Territory** targeting wire-level and physics-level compatibility with **Protocol 84** dedicated servers—specifically **ET:Legacy (`etlded`, `legacy` mod)** and vanilla **ET 2.60b (`etmain`)**.

This document defines the workspace architecture, verified Rust crate ecosystem selections, wire protocol design, asset/rendering pipeline, exact collision/prediction physics, and phased engineering plan.

---

## 2. Architecture Decision Record: The `cgame` Compatibility Fork

Unlike Quake 3 (portable QVM bytecode), Wolfenstein: Enemy Territory compiles `cgame` and `ui` as **native OS shared libraries** (`.so` / `.dll` / `.dylib`) distributed by servers inside `.pk3` packs.

### Decision: Pure-Rust Client First, Engine-Trait Boundary Always

1. **Primary v1.0 Architecture (Pure Rust):**
   - Implement `etmain` and `ET:Legacy` (`legacy` mod) `cgame` and `ui` logic natively in Rust (`etgold-cgame`).
   - **Benefits:** Full cross-platform support (Linux x86_64/ARM64, Windows, macOS Apple Silicon), memory safety, direct ECS integration, zero 32-bit/64-bit ABI mismatch issues, and clean Bevy rendering/UI.
   - **Trade-off:** Closed-source mods (`etpro`, `jaymod`, `silent`, `nitmod`) are not supported out of the box.

2. **Future Escape Hatch (Optional FFI Host Layer — Post-v1.0):**
   - Define a strict `ClientEngineApi` trait separating engine services (`net`, `vfs`, `clipmap`, `render_scene`, `audio`, `cvar`, `input`) from `CGameModule`.
   - Because `cgame` interacts with id Tech 3 solely through a single C `vmMain` / `syscall` dispatch function, keeping this boundary clean makes it feasible to add an optional `etgold-cgame-ffi` crate (using `libloading 0.9.1`) later for native mod binaries on matching OS/architectures without refactoring the core engine.

---

## 3. Cargo Workspace Architecture

Core protocol, file format, and physics logic live in **Bevy-independent crates** so they compile rapidly and can be fuzzed and tested headlessly against `etlded`.

```mermaid
graph TD
    Client["etgold-client (Bevy 0.20 App, Renderer, Audio, UI, Input)"]
    CGame["etgold-cgame (etmain / ET:Legacy Game Logic & HUD State)"]
    Net["etgold-net (Protocol 84, Netchan, Huffman, Delta Snapshots, Master Query)"]
    Physics["etgold-physics (CM_BoxTrace, ClipMap, bg_pmove, Prediction)"]
    Shader["etgold-shader (Q3 .shader AST, Parser & Material IR)"]
    Models["etgold-models (.md3, .mds, .mdm/.mdx, .tag, .skin)"]
    Bsp["etgold-bsp (IBSP v47 Parser, Lightmaps, Bezier Patches, PVS)"]
    Vfs["etgold-vfs (.pk3 Archive Overlay, Precedence, sv_pure MD4/CRC32)"]
    Cvar["etgold-cvar (Cvars, Flags, InfoStrings, .cfg & Console Commands)"]

    Client --> CGame
    Client --> Net
    Client --> Physics
    Client --> Shader
    Client --> Models
    Client --> Bsp
    Client --> Vfs
    Client --> Cvar

    CGame --> Physics
    CGame --> Net
    CGame --> Cvar
    Physics --> Bsp
    Net --> Vfs
    Net --> Cvar
    Shader --> Vfs
    Models --> Vfs
    Bsp --> Vfs
```

### Crate Responsibilities

| Crate | Bevy Dep? | Core Responsibility |
| :--- | :--- | :--- |
| `etgold-cvar` | No | Typed cvars with idTech3 flags (`ARCHIVE`, `USERINFO`, `SERVERINFO`, `CHEAT`, `LATCH`, `ROM`), Quake `InfoString` (`\key\val`), command tokenizer, `etconfig.cfg` parser/writer, Quake color code parser (`^0`–`^z`). |
| `etgold-vfs` | No | Layered virtual filesystem over `etmain/` + `fs_game/` directories and `.pk3` (ZIP) files in exact reverse-alphabetical precedence; case-insensitive lookup; `sv_pure` MD4/CRC32 pak checksum calculation; HTTP `.pk3` autodownload client. |
| `etgold-bsp` | No | Wolfenstein: ET **IBSP v47** parser: entities lump, shaders, planes, nodes, leaves, leaf faces/brushes, models (`*0`, `*1`...), brushes, brush sides, vertices, meshverts, fogs, faces (polygon, Bezier patch, mesh, billboard), lightmaps, lightgrid, and PVS visdata; Bezier patch tessellation. |
| `etgold-models` | No | Parsers and runtime evaluators for `.md3` (vertex morph meshes & tags), `.mds` (RTCW/ET skeletal), `.mdm` + `.mdx` (ET split mesh + skeleton animation), `.tag` files, `.skin` overrides, and character animation configs (`character.cfg`). |
| `etgold-shader` | No | Parser (`winnow`) and semantic IR for Quake 3 / W:ET `.shader` scripts (`surfaceparm`, `cull`, `skyParms`, `fogParms`, `deformVertexes`, multi-stage `map`/`clampMap`/`animMap`/`$lightmap`, `blendFunc`, `rgbGen`, `alphaGen`, `tcGen`, `tcMod`). |
| `etgold-net` | No | Protocol 84 UDP transport, OOB commands (`getstatus`, `getinfo`, `getchallenge`, `connect`, master `getservers`), Netchan sequence/fragmentation, exact adaptive Huffman bitstream (`msg.c`), delta-compressed `entityState_t` & `playerState_t` snapshots, reliable server/client commands, `usercmd_t` encoding, ET:Legacy protocol extensions. |
| `etgold-physics` | No | Exact BSP `ClipMap` (`CM_BoxTrace`, `CM_TransformedBoxTrace`, `CM_PointContents`, brush-model traces for doors/tanks/bridges) and `bg_pmove` movement simulation (ground/air/water/ladder, strafe-jump acceleration, step-slide, `SnapVector`, `pmove_fixed`, crouch/prone stances, stamina). |
| `etgold-cgame` | No | Client-side game state machine for `etmain` and `legacy`: configstring decoding, snapshot interpolation, client-side prediction & error smoothing, entity event dispatch (gunfire, footsteps, explosions, brass/particles), weapon state machines, player bone posing, HUD/limbo/command-map view-models. |
| `etgold-update` | No | Self-updater: rate-limit-free GitHub Releases discovery, `SHA256SUMS.txt` verification, bounded archive extraction, install planning (in-place swap, macOS `.app` swap, Windows installer handoff, manual fallback) and `clean_previous`. |
| `etgold-mirror-pack` | No | CLI that packs a directory of `.pk3`s into the flat `<sha256>.pk3` + `index.tsv(.gz)` community mirror layout consumed by `etgold-vfs`'s mirror fallback. |
| `etgold-client` | **Yes** | Bevy 0.20 application shell: `idTech3 → Bevy` coordinate bridge, BSP/model mesh builders, Q3 shader-to-WGSL `Material` pipeline, PVS culling, `bevy_seedling` spatial audio, `bevy_ui` HUD/menus, `bevy_egui` dev tools & console, raw mouse + Quake keybind input dispatcher. |

---

## 4. Verified Rust Ecosystem Audit (November 2026)

Every crate below was audited directly against crates.io for version currency, license compatibility, and **Bevy 0.20** support (toolchain: `rustc 1.100.0`, `bevy 0.20.1`).

### 4.1 Adopted Crates

| Domain | Crate | Version | License | Role & Rationale |
| :--- | :--- | :--- | :--- | :--- |
| Game Engine | `bevy` | `0.20.1` | MIT / Apache-2.0 | ECS, `wgpu` rendering, asset loading, windowing, UI, task pools. |
| Math | `glam` | (via Bevy) | MIT / Apache-2.0 | Fast `Vec3`/`Quat`/`Mat4` math shared across physics, models, and rendering. |
| PK3 Archives | `zip` | `9.8.2` | MIT | Mature ZIP reader with random access and raw entry CRC32 headers needed for `sv_pure` checksums. Prefer `deflate-flate2-zlib-rs` feature to minimize C dependencies. |
| Compression | `flate2` | `1.1.11` | MIT / Apache-2.0 | Pure-Rust DEFLATE backend (`miniz_oxide` / `zlib-rs`) for PK3 extraction and any compressed streams. |
| Pure Checksums | `md4` + `crc32fast` | `0.11.0` / `1.5.6` | MIT / Apache-2.0 | Required for id Tech 3 `Com_BlockChecksum` / `FS_ReferencedPakChecksums` (`sv_pure 1` verification). |
| Binary Parsing | `bytemuck` + `binrw` | `1.25.2` / `0.15.2` | MIT / Apache-2.0 | Safe zero-copy struct casting (`bytemuck`) for flat BSP/MD3 lumps and declarative little-endian binary readers (`binrw`) for `.mdm`/`.mdx`/`.mds`. |
| Text Parsing | `winnow` | `1.0.5` | MIT | Fast, zero-copy parser combinators for `.shader` scripts, BSP entity lumps, `.skin`, `.cfg`, and `character.cfg` files. |
| Networking I/O | `socket2` | `0.6.5` | MIT / Apache-2.0 | Fine-grained non-blocking UDP socket control (buffer sizes, IPv4/IPv6 dual-stack, TOS/DSCP) without requiring a full async runtime. |
| HTTP Autodownload | `ureq` | `3.5.2` | MIT / Apache-2.0 | Lightweight synchronous HTTP/HTTPS client (`rustls`, zero `tokio` overhead) run on Bevy's `IoTaskPool` for `sv_wwwBaseURL` `.pk3` downloads. |
| Image Decoding | `image` | `0.25.10` | MIT / Apache-2.0 | Decodes `.tga`, `.jpg`, `.png`, `.dds` textures found in W:ET `.pk3` files (already in Bevy's dependency tree); also supports optional procedural normal/roughness generation. |
| GPU Particle VFX | `bevy_hanabi` | `0.20.0` | MIT / Apache-2.0 | Bevy 0.20 compatible (`^0.20`) GPU compute-shader particle system for explosions, embers, sparks, flamethrower flames, volumetric smoke plumes, shell debris, and rain/snow weather. |
| Spatial Audio | `bevy_seedling` | `0.9.0` | MIT / Apache-2.0 | Bevy 0.20 compatible Firewheel audio graph (updated Nov 2026); native WAV/OGG via `symphonia 0.6.1`, spatial attenuation, mixing buses, and optional Steam Audio HRTF (`bevy_steam_audio`). |
| Dev UI / Inspector | `bevy_egui` | `0.43.1` | MIT | Bevy 0.20 compatible immediate-mode UI for debug overlays, packet/netgraph inspector, shader debugger, and rapid prototyping. |
| Optional Native FFI | `libloading` | `0.9.1` | ISC | Reserved solely for the optional post-v1.0 `cgame` native shared library host. |

### 4.2 Evaluated & Rejected / Deferred Crates

| Crate | Checked Version | Decision | Reason |
| :--- | :--- | :--- | :--- |
| `qbsp` + `bevy_trenchbroom` | `0.17.0` / `0.16.0` | **Reject** (Reference Only) | Active and well-engineered, but supports **Quake 1, Quake 2, and GoldSrc BSPs only**—not Quake 3 / RTCW / W:ET IBSP v47. Good architectural reference for Bevy lightmap meshing. |
| `bsp` / `quake3_loader` | `0.1.2` / `0.2.0` | **Reject** | Unmaintained minimal IBSP v46 (Q3A) parsers; missing W:ET IBSP v47 extensions, Bezier patch tessellation, and clipmap brush tracing. |
| `oxipkx` | `1.0.0` | **Evaluate / Prefer `zip`** | Interesting zero-dep PK3 parser, but `zip 9.8.2` is battle-tested across malformed community `.pk3` archives and cleanly exposes raw CRC32 metadata required for `sv_pure`. |
| `cvars` | `0.4.2` | **Reject** | Licensed **AGPL-3.0-or-later** and lacks Quake-specific flags (`CVAR_USERINFO`, `CVAR_LATCH`, `CVAR_CHEAT`) and `InfoString` serialization. Writing `etgold-cvar` is ~400 lines and clean. |
| `bevy_kira_audio` | `0.27.1` | **Fallback** | Bevy 0.20 compatible and solid, but `bevy_seedling` (Firewheel) offers lower latency, modular DSP/spatial graphs, and tighter alignment with Bevy's audio direction. |
| `bevy_enhanced_input` / `leafwing-input-manager` | `0.27.2` / `0.22.0` | **Defer / Skip** | Both are Bevy 0.20 compatible, but W:ET keybinds execute arbitrary Quake console commands (`bind MOUSE1 "+attack"`, `bind x "vstr toggle_sprint"`). A thin Quake bind table over Bevy's native `ButtonInput` / `AccumulatedMouseMotion` fits `etconfig.cfg` far better. |
| `avian3d` / `bevy_rapier3d` | — | **Reject for Player Physics** | Generic rigid-body/KCC physics cannot reproduce id Tech 3 brush epsilon math, strafe-jump acceleration, or `pmove_fixed` integer velocity snapping, causing continuous server misprediction. |
| `bevy_console` | `0.19.0` | **Optional Dev Tool** | Bevy 0.20 compatible (wraps `bevy_egui 0.43`), useful for quick early debugging, but final drop-down console should be custom-built over `etgold-cvar` to support Quake color codes (`^1`–`^z`), `;` command chaining, `vstr` expansion, and tab completion. |

---

## 5. Subsystem Deep Dives

### 5.1 Virtual Filesystem (`etgold-vfs`) & `sv_pure`
- **Search Order:**
  1. Unpacked files in `<homepath>/<fs_game>/` then `<basepath>/<fs_game>/`
  2. `.pk3` archives in `<fs_game>/` in **reverse lexicographical order** (`zzz_custom.pk3` overrides `pak0.pk3`)
  3. Unpacked files and `.pk3` archives in `etmain/` in reverse lexicographical order
- **Pure Server Mode (`sv_pure 1`):**
  - When the server sends `CS_SYSTEMINFO` containing `sv_paks` (space-separated signed 32-bit checksums) and `sv_pakNames`, the VFS restricts file resolution strictly to matching `.pk3` archives (plus allowed client-side configs) and computes the exact `cp` (`pure` response) checksum list using id Tech 3's MD4-over-CRC32 algorithm (`FS_ReferencedPakChecksums`).
- **Autodownload:**
  - Respects `sv_wwwDownload` / `sv_wwwBaseURL` (HTTP/HTTPS download via `ureq` on `IoTaskPool` with progress channel and strict path-traversal sanitization so servers can never write outside the game home directory).
  - Supports fallback legacy UDP `download` command flow when HTTP is disabled.

### 5.2 Network Protocol (`etgold-net`) — Protocol 84 & ET:Legacy
- **Transport:** Non-blocking UDP socket (`socket2`) on a dedicated network thread or `PreUpdate` polling system; maintains 32-bit `qport` per session.
- **Out-of-Band (OOB) Layer:** Packets prefixed with `0xFFFFFFFF` (uncompressed ASCII):
  - Master server browser: `getservers 84 full empty` → parse 6-byte IPv4+port entries (`\xxxxpp`).
  - Server query: `getstatus` / `getinfo` → parse `\key\val` serverinfo + player score/ping/name lines.
  - Handshake: `getchallenge` → `challengeResponse <challenge>` → `connect "<huffman-compressed userinfo>"` → `connectResponse`.
- **Netchan Layer:**
  - 32-bit outgoing sequence, 32-bit reliable acknowledge, fragmentation flag (`FRGMNT_BIT = 1 << 31`) splitting payloads > `1400` bytes into `FRAGMENT_SIZE = 1300` chunks and reassembling in order.
  - ET 2.60b / ET:Legacy **packet scrambling/XOR** (`CL_Netchan_Encode` / `CL_Netchan_Decode`): XORs payload bytes using challenge, serverId, and reliable command string key! *(Critical detail—forgetting this causes immediate garbage after `connectResponse`.)*
- **Adaptive Huffman Bitstream (`msg.c`):**
  - Implements id Tech 3's exact `Huff_Init` (pre-seeded with the 256-symbol `msg_hData` frequency table) and `MSG_ReadBits` / `MSG_WriteBits` (raw bits for `<= 0` or non-byte aligned fields; Huffman-coded per byte for 8/16/32-bit aligned values).
  - Supports `MSG_ReadDeltaEntity` and `MSG_ReadDeltaPlayerstate` using exact bit-field tables for Protocol 84 (`etmain`) and **ET:Legacy protocol extensions** (negotiated via `etVersion` / `protocol` userinfo & `legacy` mod configstrings).
- **Packet Flow:**
  - Server → Client (`svc_ops_e`): `svc_gamestate` (configstrings `0..1024`, entity baselines), `svc_serverCommand` (reliable string commands like `cs`, `print`, `cp`, `disconnect`), `svc_snapshot` (delta from prior `deltaNum` snapshot, `areamask`, `playerState_t`, changed/removed `entityState_t`), `svc_download`, `svc_EOF`.
  - Client → Server (`clc_ops_e`): `clc_move` / `clc_moveNoDelta` (redundant bundle of the last `cl_packetdup + 1` delta-encoded `usercmd_t` frames), `clc_clientCommand` (reliable commands like `team`, `class`, `say`, `vsay`, `cp <pure checksums>`), `clc_EOF`.

### 5.3 Map Loading, Enhanced Lighting, Graphics & VFX (`etgold-bsp`, `etgold-shader`, `etgold-client`)
- **Coordinate System Bridge:**
  - All physics, networking, and `cgame` stay in **id Tech 3 Z-up** (`X` East, `Y` North, `Z` Up).
  - At mesh upload and transform sync boundaries only, apply the right-handed orthonormal basis conversion:
    ```text
    Bevy.x =  ET.x
    Bevy.y =  ET.z
    Bevy.z = -ET.y
    ```
    *(Keeping `1.0 Bevy unit = 1 Quake unit` with `near = 4.0, far = 32768.0` matches ET's exact projection frustum and avoids float scaling bugs; directional shadow cascade distances and volumetric fog ranges are scaled accordingly in Quake units.)*
- **IBSP v47 Geometry & Visibility:**
  - **Polygon (`MST_PLANAR`) & Triangle Soup (`MST_TRISURF`):** Batch faces by `(shader_index, lightmap_index)` into Bevy `Mesh` assets with `UV_0` (diffuse), `UV_1` (lightmap), vertex normals/tangents, and vertex colors (`COLOR_0`).
  - **Bezier Curved Patches (`MST_PATCH`):** Tessellate quadratic 3×3 biquadratic patches with higher default subdivision smoothness (`r_subdivisions` 6–8) for clean curved arches and terrain without polygonal stepping, preserving exact control-point normals and lightmap UVs.
  - **Inline Brush Models (`*1`, `*2`, ...):** Built as separate `Mesh` handles spawned onto dynamic ECS entities driven by server `entityState_t` (`pos`/`apos` trajectories for doors, elevators, tanks, constructible stages), casting and receiving real-time shadows.
  - **Visibility (PVS):** Determine camera leaf via BSP tree traversal, read cluster bitvector from `visdata`, and toggle visibility of cluster-grouped static batches (supplementing Bevy's frustum culling).
- **Hybrid Lighting Pipeline (Baked Lightmaps + Real-Time PBR):**
  - **HDR-Calibrated Lightmaps & Lightgrid:** Decode 128×128 RGB lightmaps into linear HDR space (preserving original bounced global illumination) and sample the 3D BSP `lightgrid` lump to provide rich ambient bounce for dynamic characters and weapons.
  - **Real-Time Directional Sun & Cascaded Shadow Maps (CSM):** Extract `q3map_sun` / `q3map_sunExt` direction, color, and elevation from map sky shaders (with sensible per-map fallback) to drive a Bevy `DirectionalLight` with `CascadeShadowConfig`, giving crisp real-time shadows from players, vehicles, trees, and moving brush doors without double-darkening already shadowed baked regions.
  - **Dynamic Combat & World Point Lights:** Spawn pooled, shadow-optional Bevy `PointLight`s for muzzle flashes, Panzerfaust rockets, grenade/artillery/airstrike blasts, flamethrower streams, burning tanks, dynamite sparks, and world torches/lamps (extracted from BSP entities/shaders).
- **Material-Aware PBR Surface Augmentation & Q3 `.shader` Pipeline:**
  - Parse all `scripts/*.shader` files from VFS into `ShaderDef` structs and compile into a custom Bevy `Material` / `MaterialExtension<StandardMaterial>` (`Q3EnhancedMaterial`) backed by WGSL supporting:
    - Full Q3 shader stages: `tcMod` (`scroll`, `rotate`, `scale`, `turb`, `stretch`, `transform`), `tcGen` (`base`, `lightmap`, `environment`), `rgbGen`/`alphaGen` waveforms, `deformVertexes` (`wave`, `autoSprite`, `autoSprite2`, `bulge`, `move`), blend modes, `alphaFunc`, culling, and skybox portals (`skyParms`).
    - **Automatic PBR Enrichment:** Infer base roughness, metallic, and specular response from `.shader` `surfaceparm` tokens (`metalsteps`, `woodsteps`, `gravelsteps`, `snowsteps`, `glass`, `slick`, `water`) and generate cached subtle normal/roughness detail maps from diffuse textures at load time (or seamlessly bind drop-in community HD/PBR `_n` / `_r` / `_m` override packs when present in VFS).
    - **Upgraded Water & Glass:** Automatically elevate `surfaceparm water` shaders with animated dual-scrolling normal ripples, Fresnel reflections, and depth-based tint/absorption while keeping exact underwater visibility parity.
- **Modern GPU-Accelerated Effects (`bevy_hanabi 0.20.0`) & Atmosphere:**
  - **Soft Depth-Blended Particles:** Replace harsh flat billboard quads with depth-faded GPU compute particles for explosions, shockwaves, artillery fireballs, flying sparks/embers, wood/stone/metal impact chips, brass shell ejections, flamethrower jets, and lingering smoke plumes.
  - **Gameplay-Fair Smoke & Decals:** Ensure Covert Ops smoke grenades and vehicle smoke match server occlusion radius/duration identically across presets; project persistent bullet holes, blast scorch marks, and blood/snow footprints onto BSP geometry.
  - **Volumetric Fog & Dynamic Weather:** Translate BSP `fogParms` into smooth Bevy atmospheric/volumetric fog volumes and drive GPU-accelerated rain/snow particles (for maps like *Radar*, *Fuel Dump*, *Railgun*) clipped cleanly against overhead BSP ceilings via sky-height maps.
- **Post-Processing Stack & Visual Presets (`r_visualPreset`):**
  - Bevy 0.20 HDR pipeline with **AgX / ACES Filmic tonemapping**, selective subtle **Bloom** (muzzle flashes, explosions, embers, bright skies), **SSAO** (`ScreenSpaceAmbientOcclusion`), **16x anisotropic filtering**, and configurable anti-aliasing (**MSAA / TAA / FXAA**).
  - Three built-in presets switchable live without restarting:
    - `enhanced` *(v1.0 Default)*: Hybrid PBR/lightmaps, CSM sun shadows, dynamic combat lights, `bevy_hanabi` GPU VFX, subtle HDR bloom, SSAO, MSAA/FXAA.
    - `ultra`: High-res shadow cascades, volumetric fog, higher particle density, TAA/4x MSAA, procedural detail normals.
    - `classic` / `competitive`: Disables bloom, SSAO, extra dynamic shadows, and heavy post-processing; switches to crisp classic lightmap rendering for 250+ FPS maximum competitive visibility.

### 5.4 Models & Skeletal Animation (`etgold-models`)
- **`.md3`:** Weapons, pickups, debris, map props, and heads—keyframe vertex morphing (compressed 16-bit positions + lat/long normals) with named `.tag` attachment transforms.
- **`.mdm` + `.mdx` (W:ET Character Pipeline):**
  - `.mdx` stores the skeletal bone hierarchy, compressed Euler/quaternion animation frames, and torso/leg bone masks (allowing independent upper-body aiming/reloading and lower-body running/crouching animations).
  - `.mdm` stores LOD surfaces with weighted bone skinning (up to 4 bones/vertex) and tag attachments (`tag_weapon`, `tag_head`, `tag_torso`).
  - Evaluate bone matrices on CPU (or upload joint palette to Bevy `SkinnedMesh` / GPU storage buffer) and attach `.md3` heads, helmets, backpacks, and weapons hierarchically via tags.
- **`.mds`:** Legacy RTCW combined skeleton+mesh format supported for custom maps and older models.

### 5.5 Exact Collision & Movement Prediction (`etgold-physics`)
- **BSP ClipMap:**
  - Load planes, nodes, leaves, leafbrushes, brushes, brushsides, and inline submodels directly from `etgold-bsp`.
  - Implement `CM_BoxTrace` (axial AABB swept against convex brush bevel planes with `SURFACE_CLIP_EPSILON = 0.125`) and `CM_TransformedBoxTrace` (handling rotated brush entities like tanks and swinging doors).
  - Support dynamic entity bounding boxes (other players, constructibles, crates) via `CM_TempBoxModel`.
- **Client-Side Prediction (`bg_pmove`):**
  - Buffer the last 64 unacknowledged `usercmd_t` commands (`CMD_BACKUP = 64`).
  - Every tick: start from the latest server-confirmed `playerState_t`, replay all `usercmd_t` with `serverTime > ps.commandTime` through `Pmove`, using identical `pmove_fixed` / `pmove_msec` stepping (`8ms` default).
  - Compare predicted origin against newly arrived server snapshot; if `delta > 0.1` Quake units, smoothly decay prediction error over `100ms` (`cg_errordecay`) unless teleported.
  - Replicate exact W:ET movement mechanics: sprint stamina drain/regen, crouch/prone bounding-box transitions (`mins/maxs` + `viewheight`), leaning (`Q`/`E` camera offset + wall clip trace), ladder detection (`SURF_LADDER`), water levels, and `SnapVector` rounding.

### 5.6 Audio, Input & UI (`etgold-client`)
- **Audio (`bevy_seedling`):**
  - Load `.wav` and `.ogg` sounds from `etgold-vfs` into Bevy asset handles.
  - Map server entity sound events (`EV_GENERAL_SOUND`, `EV_GLOBAL_SOUND`, `EV_FIRE_WEAPON`, `entityState.loopSound`) to Firewheel spatial emitters synced to entity positions (transformed to Bevy Y-up).
  - Separate gain buses: Master, Effects, Music, Voice/Announcer (`vsay`), UI.
- **Input & Config:**
  - Capture raw mouse deltas via `AccumulatedMouseMotion`, convert to 16-bit signed `usercmd_t.angles` (`ANGLE2SHORT`) with `sensitivity`, `m_pitch`, `m_yaw`, and optional `cl_mouseAccel`.
  - Keybind dispatcher maps physical keys to Quake commands (`+forward`, `+back`, `+moveleft`, `+moveright`, `+moveup`, `+movedown`, `+sprint`, `+attack`, `+reload`, `+activate`, `+leanleft`, `+leanright`, `weapnext`, `weaponbank N`, `vstr`).
- **UI:**
  - **Game HUD & Menus (`bevy_ui`):** Main menu, Server Browser, Download Progress modal, Limbo Menu (team/class/weapon/spawnpoint), Command Map (rendered over levelshot texture with live entity/objective markers), Scoreboard, Kill Feed, Chat/Vsay overlays, Voting bar.
  - **Developer Tools (`bevy_egui`):** Toggleable netgraph, packet/snapshot inspector, BSP/shader wireframe & cluster debug overlay, entity state inspector.

---

## 6. Phased Engineering Roadmap & Exit Criteria

| Phase | Focus | Key Deliverables | Automated Exit Gate |
| :--- | :--- | :--- | :--- |
| **Phase 0** | Workspace & Harness | Cargo workspace skeleton, `etgold-cvar`, `etgold-vfs`, CI (`fmt`, `clippy`, `test`), local `etlded` Docker/script test runner. | `cargo test --workspace` green; VFS lists & checksums local `etmain` `.pk3`s identically to `etlded`. |
| **Phase 1** | Map Viewer & Enhanced Lighting | `etgold-bsp` (IBSP v47 + Bezier patches + lightmaps), `etgold-shader` (PBR augmentation + water), Bevy HDR/CSM/SSAO lighting & free-cam viewer. | Load stock `oasis` & `goldrush` locally at ≥ 144 FPS (Enhanced) / ≥ 250 FPS (Classic) with hybrid shadows, water, and skybox. |
| **Phase 2** | Protocol 84 Spectator | `etgold-net` (OOB, Netchan + XOR scramble, Huffman, delta snapshots, `sv_pure`, HTTP autodownload), Server Browser, Spectator camera. | Headless integration test connects to local `etlded`, passes `sv_pure 1`, receives 500 consecutive snapshots with 0 decode errors. |
| **Phase 3** | Exact Movement & Prediction | `etgold-physics` (`CM_BoxTrace`, `bg_pmove`, `pmove_fixed`), `usercmd_t` input streaming, prediction reconciliation. | Differential physics test matches `etlded` positions within `< 0.01` Quake units across strafe-jumps, ramps, ladders, doors, and prone/crouch. |
| **Phase 4** | Models, Combat, VFX & `cgame` | `etgold-models` (`.md3`, `.mdm`/`.mdx`, `.mds`, `.tag`), `etgold-cgame` (weapons, events, class mechanics), `bevy_hanabi` GPU VFX, dynamic combat lights & decals, `bevy_seedling` audio. | Playable 1v1 and bot-filled matches on local `etlded` (`etmain` & `legacy`) with all 5 classes and GPU explosions/smoke/weather functional. |
| **Phase 5** | Full HUD, Presets & Polish | Limbo menu, interactive Command Map, Scoreboard, Fireteams, Voting, `vsay` menus, `Enhanced`/`Ultra`/`Classic` graphics presets, `etconfig.cfg` import, cross-platform builds. | Play full 3-map campaign on a public ET:Legacy server with zero crashes, disconnects, or missing UX flows. |
| **Phase 6** *(Optional)* | Native Mod FFI Exploration | Prototype `etgold-cgame-ffi` via `libloading` against `cgame.mp.x86_64.so` / `cgame_mp_x86.so`. | Evaluate feasibility & maintenance cost before committing to legacy binary mod support. |

---

## 7. Key Technical Risks & Mitigations

| Risk | Severity | Impact | Mitigation |
| :--- | :--- | :--- | :--- |
| **Protocol / Huffman / XOR Subtlety** | High | Server immediately drops connection or sends undecodable snapshots. | Build deterministic golden-packet unit tests directly against packet captures (`pcap`) from a real ET:Legacy client talking to local `etlded`. |
| **Prediction Drift (`bg_pmove`)** | High | Subtle float or rounding differences cause jittery rubberbanding on stairs, slopes, or strafe-jumps. | Keep all physics in native Z-up `f32`, port `SnapVector` & `pmove_fixed` faithfully, and run automated differential trajectory checks against `etlded`. |
| **Shader Complexity, Hybrid Lighting & Draw Calls** | Medium | W:ET maps use hundreds of custom multi-pass `.shader` scripts; combining baked lightmaps with real-time CSM shadows and PBR can cause double-shadowing or tank FPS. | Batch static geometry by `(shader, lightmap)`, separate ambient lightmap vs. sun shadow modulation cleanly, pool dynamic lights, sort transparent stages strictly by Q3 `sort` keys, and verify frame budgets on both `Enhanced` and `Classic` presets. |
| **ET:Legacy vs. Vanilla `etmain` Protocol Drift** | Medium | ET:Legacy adds optional protocol/cgame extensions (`legacy` mod) beyond stock 2.60b. | Isolate mod-specific netfield tables and configstring parsers behind a `ProtocolProfile` trait (`Et260b` vs. `EtLegacy`). |
| **Untrusted Server Data / Malformed Custom Maps** | Medium | Community servers ship decades-old broken `.pk3`/`.bsp`/`.shader` files or malicious paths. | Enforce strict bounds checks in all parsers, sanitize all VFS/download paths against `..` traversal, fuzz parsers with `cargo-fuzz`, and degrade gracefully on missing assets. |
| **Bevy Minor Version Churn** | Low–Medium | Bevy releases breaking API updates every ~3–4 months. | Confine all `bevy` imports to `etgold-client`; keep 80%+ of domain code in Bevy-free workspace crates. |
