# ETGold — Mission Statement

## Mission

**Bring Wolfenstein: Enemy Territory into the modern era with a safe, fast, cross-platform client built in Rust and Bevy that plays faithfully on live Enemy Territory servers.**

Wolfenstein: Enemy Territory remains one of the finest team-based objective shooters ever created—celebrated for its class synergy, tight movement mechanics, objective flow, and community-run servers. Yet the original id Tech 3 client codebase is over two decades old, written in legacy C with aging OpenGL pipelines, fragile memory safety, and brittle platform support on modern operating systems and architectures.

ETGold exists to preserve everything players love about Enemy Territory while rebuilding the client foundation from the ground up for the next twenty years.

---

## Vision

A player on a modern Linux desktop, Windows gaming rig, or Apple Silicon Mac should be able to launch ETGold, point it at their W:ET data directory, browse live servers, click join, and immediately drop into *Oasis*, *Gold Rush*, or *Supply Depot* at locked high frame rates—with crisp modern rendering, authentic strafe-jump physics, clear spatial audio, and zero friction.

---

## Core Values

1. **Gameplay Feel Is Sacred**
   Movement, trick-jumping, weapon timing, hit registration feedback, and camera responsiveness must feel indistinguishable from a well-tuned ET client. Modernized visuals elevate immersion and atmosphere without ever obscuring player silhouettes or breaking competitive sightlines.

2. **Real Server Compatibility First**
   ETGold is not a single-player tribute or a separate incompatible game. Compatibility with real Protocol 84 servers (starting with `etmain` and `ET:Legacy`) is the primary measure of progress at every milestone.

3. **Modernized Visuals & Atmosphere Out of the Box**
   From the initial v1.0 release, ETGold breathes new life into classic W:ET maps using Bevy's `wgpu` renderer—combining original baked lightmaps with real-time dynamic lighting and shadows, material-aware PBR surface response, upgraded water and atmospheric fog, GPU-accelerated particles/explosions, and subtle HDR post-processing—while providing a clean Classic/Competitive preset for players who prefer stripped-back esports visuals.

4. **Modernity Without Bloat**
   Leverage Rust's memory safety and Bevy's modular ECS and `wgpu` renderer to deliver fast startup, crash resilience, modern Vulkan/DX12/Metal graphics, and native HiDPI UI—while keeping the binary lean and responsive.

5. **Transparent, Testable Engineering**
   Every legacy quirk—adaptive Huffman bitstreams, `sv_pure` checksum ordering, BSP brush epsilon values, `pmove_fixed` rounding—is documented, isolated in pure-Rust crates, and verified with automated tests against a real dedicated server (`etlded`).

6. **Respect for the Community & Ecosystem**
   ETGold complements—rather than fragments—the existing W:ET and ET:Legacy communities. We honor existing `.cfg` conventions, server browser standards, and map/asset formats so players and server admins do not have to choose between worlds.

---

## Strategic Scope & Non-Goals

### In Scope
- Full Protocol 84 UDP client compatible with ET 2.60b and ET:Legacy dedicated servers (`etmain` and `legacy` mods as primary targets).
- Complete asset pipeline for W:ET `.pk3` archives, IBSP v47 maps, `.md3`/`.mds`/`.mdm`/`.mdx`/`.tag` models, Q3 `.shader` scripts, and `.wav`/`.ogg` audio.
- **Upgraded v1.0 Lighting, Graphics & Effects:** Hybrid PBR + baked lightmap lighting, real-time dynamic shadows and weapon/explosion lights, enhanced water/atmosphere/weather, GPU-accelerated particles and soft smoke/fire effects, HDR tonemapping/bloom/SSAO, and a Competitive/Classic preset toggle.
- Exact client-side BSP collision and `bg_pmove` prediction matching server physics.
- Modern Bevy UI (server browser, HUD, limbo menu, scoreboard, command map, drop-down developer console) with familiar W:ET ergonomics.
- Clean architectural boundaries that allow exploring an optional native `cgame` FFI bridge in the future for broader legacy mod compatibility.

### Explicit Non-Goals (At Least Through v1.0)
- **Not a Server Replacement:** ETGold focuses strictly on the client. Existing `etlded` servers already run reliably and serve as our compatibility oracle.
- **Not Shipping Game Assets:** ETGold will never bundle or redistribute original W:ET `.pk3` assets.
- **Not Replacing Competitive Physics With Generic Engines:** We will not approximate ET movement using Rapier, Avian, or arbitrary physics engines.
- **No PunkBuster Support:** PunkBuster has been officially discontinued for W:ET for years and will not be implemented.
- **No Closed-Source Mod Reverse-Engineering in Core Milestones:** Closed-source mods (e.g., ETPro, Jaymod) are out of scope for the pure-Rust v1.0 client; any future support will come only via an optional, isolated FFI host layer if pursued later.

---

## Licensing & Clean-Room Posture

Wolfenstein: Enemy Territory and ET:Legacy source code are licensed under **GPLv3** (with some id Tech 3 heritage under GPLv2/GPLv3).

- **Decision Point for Repository License:** Because implementing bit-exact Protocol 84 Huffman tables, `entityState_t` netfields, and `bg_pmove` math benefits enormously from directly consulting ET:Legacy's GPLv3 source code, ETGold should adopt **GPL-3.0-or-later** for the client application (or strictly separate clean-room permissively licensed format-parsing crates from GPLv3 protocol/gameplay crates).
- **Zero Proprietary Assets:** All test fixtures committed to the repository must be minimal, synthetic, or permissively licensed (e.g., tiny custom-compiled test BSPs or mock packets), never extracted from retail W:ET `.pk3` files.
- **Dependency Hygiene:** Avoid incompatible copyleft dependencies in permissively licensed sub-crates (for example, do not pull AGPL crates into core libraries).
