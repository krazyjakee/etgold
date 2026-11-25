# ETGold — Design Guidelines

This document defines the engineering, architectural, and UX principles that govern every crate, system, and pull request in ETGold.

---

## 1. Architectural Principles

### 1.1 Separate Protocol & Data Formats from Bevy
Core domain logic **must live in pure-Rust, Bevy-agnostic library crates** (`etgold-vfs`, `etgold-bsp`, `etgold-models`, `etgold-shader`, `etgold-net`, `etgold-physics`, `etgold-cvar`).
- **Why:** Pure-Rust crates compile in seconds, run headless unit/property/fuzz tests without a GPU or window, and protect core engine code from churn across Bevy minor releases (e.g., Bevy 0.20 → 0.21).
- **Rule:** Only `etgold-client` (and dedicated rendering/audio bridge crates) may depend on `bevy`.

### 1.2 Preserve an Engine / Game-Logic Boundary
Even though v1.0 implements `cgame` logic in pure Rust, keep a strict trait boundary between:
- **Client Engine Services** (networking, snapshots, VFS, clipmap tracing, renderer scene submission, audio, input, cvars), and
- **Game Logic (`cgame`)** (interpreting `entityState_t`, entity events, weapons, prediction tweaks, HUD layout).

This cleanly separates `etmain` vs. `ET:Legacy` mod differences and keeps the door open for an optional native `cgame` FFI bridge later without rewriting the engine.

### 1.3 Data-Driven ECS Over Deep Inheritance
Inside Bevy:
- Represent world entities (players, projectiles, constructibles, brush movers, pickups, emitters) as composable ECS entities keyed by their server `entity_num` (`0..1024`).
- Keep network state (`SnapshotEntityState`), interpolated render state (`InterpolatedTransform`), and visual assets (`Mesh3d`, `Material`) as distinct components updated in deterministic Bevy schedules (`PreUpdate`, `FixedUpdate`, `Update`, `PostUpdate`).
- Never mix raw socket I/O with rendering or UI systems. Network I/O runs on a dedicated non-blocking worker or `PreUpdate` polling stage communicating via typed channels/messages.

---

## 2. Fidelity & Compatibility Rules

### 2.1 Bit-Exact Wire Compatibility
When interacting with real W:ET servers, "close enough" fails immediately with disconnects or corrupt snapshots.
- **Huffman & Bitstream:** Bit ordering (LSB-first), NYT adaptive tree updates, and static frequency initialization must match ET:Legacy `msg.c` bit-for-bit.
- **Netfields:** `entityState_t` and `playerState_t` field tables, bit widths (including negative values for float/int special cases), and ordering must match the exact target protocol (`84` + ET:Legacy extensions when negotiated).
- **Pure Server Checksums (`sv_pure 1`):** PK3 search precedence (`fs_game` mod directory over `etmain`, reverse-alphabetical PK3 ordering) and MD4/CRC32 manifest generation must match `qcommon/files.c`.

### 2.2 Exact Movement Physics (`bg_pmove`)
- **No Generic Rigid-Body Substitutes:** Player movement, jumping, crouching, proning, ladder climbing, swimming, step-sliding, and knockback must execute an exact Rust port of `bg_pmove` against the BSP clipmap (`CM_BoxTrace` / `CM_PointContents`).
- **Numeric Fidelity:** Use `f32` matching C `float` precision, replicate `SnapVector` integer velocity rounding, and respect `pmove_fixed` / `pmove_msec` (`8ms` = 125 Hz default on modern servers) so client-side prediction matches the server to sub-millimeter precision.
- **Coordinate System Discipline:** id Tech 3 uses a **right-handed Z-up** coordinate system (`+X` forward/east, `+Y` left/north, `+Z` up; scale `1 unit ≈ 1 inch` / `1/32` meter-ish), whereas Bevy uses **right-handed Y-up** (`+X` right, `+Y` up, `-Z` forward).
  - **Golden Rule:** Keep **all** networking, BSP clipmap traces, `bg_pmove` physics, and `cgame` logic strictly in **native id Tech 3 Z-up Quake units**. Perform the single coordinate-basis transform (`idTech3 → Bevy Y-up`) strictly at the **rendering and spatial-audio boundary**. Never mix coordinate spaces inside physics or networking.

### 2.3 Graceful Degradation for Unknown Assets & Mods
Real community servers host decades of custom maps, quirky `.shader` scripts, and non-standard textures.
- **Never panic on malformed assets.** A missing texture renders as a clear checkerboard fallback; an unknown shader keyword logs a single deduplicated warning and skips the unsupported directive; a corrupted custom model falls back to a debug placeholder rather than crashing mid-match.
- **Case-Insensitive VFS Lookups:** W:ET originated on Windows and mixes casing freely across `.bsp`, `.shader`, and `.pk3` paths. Normalize all VFS paths to lowercase forward-slash canonical keys.

---

## 3. Rendering, Lighting & Effects Guidelines

### 3.1 Modernized Visuals by Default, Competitive Clarity Always
ETGold ships **improved lighting, graphics, and effects as the default v1.0 experience**—making classic stock and custom W:ET maps look crisp, atmospheric, and alive on modern GPUs without requiring modified server assets:
- **Hybrid Lighting:** Preserve the artistic warmth and bounce of original baked BSP lightmaps while layering real-time directional sun shadows, dynamic point lights (muzzle flashes, explosions, flamethrowers, burning tanks, torches), and SSAO for depth.
- **Material-Aware PBR Augmentation:** Automatically enrich stock textures using `.shader` `surfaceparm` metadata (metal, wood, stone, snow, glass, water) and subtle procedural normal/roughness estimation—plus seamless support for optional community HD/PBR override packs.
- **Modern Effects Without Visual Noise:** Upgrade explosions, artillery strikes, tracers, embers, muzzle flashes, water, weather, and soft depth-blended smoke using GPU-accelerated particles—carefully tuned so Covert Ops smoke screens match server gameplay opacity/radius and explosions never blind players unfairly compared to standard ET clients.
- **Instant Competitive / Classic Preset:** Always provide a one-click `Competitive / Classic` graphics preset (`r_visualPreset classic`) that disables bloom, SSAO, extra dynamic shadows, and heavy post-processing for players who want pure classic readability and maximum frame rates.

### 3.2 Shader Compilation & VFX Hygiene
- Parse `.shader` scripts into a clean, inspectable AST and compiled `ShaderProgram` IR before generating or configuring Bevy `Material` pipelines.
- Batch static BSP geometry by `(shader, lightmap_index)` so draw calls stay low (target < 350 draw calls on stock maps like `oasis` and `goldrush` even with cascaded shadow passes).
- Respect BSP PVS (Potentially Visible Set) cluster culling in addition to Bevy's frustum culling so indoor/outdoor maps maintain locked high frame rates.
- Pool dynamic lights and GPU particle emitters (`bevy_hanabi`) with strict per-frame light/particle budgets so massive artillery barrages never cause frame-time spikes.

---

## 4. Performance & Responsiveness Standards

| Metric | Target | Notes |
| :--- | :--- | :--- |
| Frame Rate (Enhanced Default) | **≥ 144 FPS** (1080p, mid-range GPU) | Hybrid PBR/lightmap lighting, dynamic shadows, SSAO, HDR bloom, GPU particles |
| Frame Rate (Competitive / Classic) | **≥ 250 FPS** (1080p, mid-range GPU) | Stripped-back esports preset; zero GC pauses |
| Frame Time P99 | **< 7 ms** (Enhanced) / **< 4.5 ms** (Competitive) | Avoid per-frame heap allocations in hot simulation & VFX loops |
| Input-to-Photon Latency | Minimal (raw mouse input, immediate client prediction) | Decouple network snapshot cadence (20–40 Hz) from render rate |
| Map Load Time | **< 2.5 seconds** for stock maps (`oasis`, `goldrush`) | Stream/parallelize texture decode, procedural normal gen, and mesh build on Bevy task pools |
| Cold Startup | **< 1.5 seconds** to main menu | Lazy-load non-essential `.pk3` contents; index headers only at startup |

---

## 5. UX & Configuration Guidelines

- **Honor Muscle Memory:** Support familiar W:ET keybinds (`WASD`, `Q`/`E` lean, `L` limbo menu, `Tab` scoreboard, `~` console, `V` quick-chat menus) and support importing core bindings/settings from existing `etconfig.cfg` files.
- **Non-Intrusive Console:** The drop-down console (`~`) is a first-class feature for players and developers alike—supporting cvar inspection, command history, tab-completion, and colored Quake text (`^1`–`^9`, `^a`–`^z`).
- **Clear Error Feedback:** Connection failures (pure server mismatch, wrong protocol, server full, missing `.pk3`, download timeout) must display actionable, plain-English messages instead of cryptic engine codes.

---

## 6. Dependency, Safety & Testing Guidelines

### 6.1 Crate Dependency Policy
- Prefer small, actively maintained, Bevy-0.20-compatible crates with permissive licenses (`MIT` / `Apache-2.0` / `BSD` / `ISC`).
- Reject unmaintained crates with known format gaps (e.g., IBSP v46-only parsers) or incompatible licenses (e.g., AGPL).
- Keep `unsafe` code strictly confined to audited boundaries (e.g., `bytemuck` casts or optional future `libloading` FFI), with `// SAFETY:` comments mandatory on every `unsafe` block.

### 6.2 Testing & Verification Strategy
Every core crate must ship with automated verification:
1. **Unit & Golden-Vector Tests:** Huffman compress/decompress roundtrips, Netchan fragmentation/reordering, `InfoString` parsing, Q3 `.shader` grammar edge cases, MD4 pure checksums.
2. **Fuzzing / Robustness:** Fuzz binary parsers (`.bsp`, `.md3`, `.mdm`/`.mdx`, `.shader`, incoming UDP packets) so untrusted server data can never panic or trigger OOM.
3. **Differential Physics Tests:** Record player inputs and positions from a real `etlded` server and verify `etgold-physics` reproduces the exact trajectory within `0.01` Quake units.
4. **Live `etlded` Integration Harness:** Automated headless client test that spins up a local `etlded` dedicated server, completes the full challenge → connect → gamestate → snapshot handshake, spawns into a team, sends `usercmd_t` movement, and asserts zero prediction desyncs or disconnects.

### 6.3 Code Quality Gates
- Zero `cargo clippy --workspace --all-targets -- -D warnings` warnings.
- Consistent `rustfmt` formatting across the workspace.
- Structured logging via `tracing` (with per-subsystem targets like `etgold::net`, `etgold::bsp`, `etgold::pmove`) rather than `println!`.
