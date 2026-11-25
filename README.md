# ETGold

**ETGold** is a modern, clean-architecture [Wolfenstein: Enemy Territory](https://www.etlegacy.com/) game client built in **Rust** and **Bevy**, designed to connect to and play on real Enemy Territory (Protocol 84 / ET 2.60b & ET:Legacy) servers.

> **Project Status:** Pre-v1.0 Player-Journey Verification & Polish (M5.1–M5.4)

## v1.0 Readiness — Player-Journey Sign-Off Matrix

v1.0 progress is measured by verified end-to-end player journeys (clean `fs_homepath`, full-plugin runtime tests, automated UI/map visual regression, audio capture, and live `etlded` playtests) rather than isolated unit tests. See [docs/product-spec.md](docs/product-spec.md#8-v10-definition-of-done--player-journey-sign-off-matrix) and [docs/testing-live-harness.md](docs/testing-live-harness.md) for the full 6-journey matrix and verification commands.

| Journey | Scope | Verification Gate |
| :--- | :--- | :--- |
| **1. Cold First Launch** | Clean `fs_homepath` → `etintro.roq` → Data Wizard & Profile/Name (`ETPlayer`) → Animated `et_clouds` Main Menu + `menu_server.wav` + un-squashed logo | Full-plugin headless test, UI screenshot suite, audio capture |
| **2. Offline Map Exploration** | Main Menu → Explore Map picker → Load stock/custom `.bsp` → Real BSP + skybox + `.sps` audio + freecam/Esc menu | Full-plugin headless test, non-blank screenshot assertion, audio capture |
| **3. Server Discovery & Join** | Main Menu → Play (auto-refresh) → Filter/Preview/Favourite → Direct Connect / Join → HTTP `.pk3` autodownload → `sv_pure 1` pass | Live `etlded` harness + E2E client playtest |
| **4. Full Match & 3-Map Campaign** | Limbo deploy → All 5 classes, weapons, viewmodels, characters, spatial/looping audio, GPU VFX, textured decals, HUD, Command Map, Scoreboard, Voting (`F1`/`F2`), Fireteams, `vsay`, Debriefing → *Oasis* → *Battery* → *Gold Rush* | Live `etlded` matrix, strict `.dm_84` audit, E2E client playtest, public campaign sign-off (#36) |
| **5. Options, Profiles & Config** | Every Options tab (ET:Legacy chrome) changes live behavior & persists across restart; `etconfig.cfg` import; live multi-profile switching; crash recovery | Full-plugin headless test, hardened `wiring_gate`, UI screenshots |
| **6. Demos & Visual Presets** | Record `.dm_84`, replay via Demo Browser, live `Ultra`/`Enhanced`/`Classic` switching, ≥ 144 FPS Enhanced / ≥ 250 FPS Classic | Classic A/B diff, 32-player benchmark, strict `.dm_84` audit |

## Documentation

> **Self-Contained HTML Field Manual:** Open [`docs/html/index.html`](docs/html/index.html) in any browser or preview pane (Paseo, Gitea, local `file://`) for the Wolfenstein: Enemy Territory themed interactive documentation—fully self-contained in a single file with inlined CSS/JS, an inline SVG architecture diagram, filterable Rust crate audit, and a `~` drop-down console.

| Document | Markdown | HTML Section | Purpose |
| :--- | :--- | :--- | :--- |
| **Overview** | [README.md](README.md) | [`docs/html/index.html`](docs/html/index.html) | Dossier landing page & project summary |
| **Mission Statement** | [docs/mission-statement.md](docs/mission-statement.md) | [`index.html#view-mission`](docs/html/index.html#view-mission) | Why ETGold exists, core values, scope boundaries, and licensing posture |
| **Design Guidelines** | [docs/design-guidelines.md](docs/design-guidelines.md) | [`index.html#view-guidelines`](docs/html/index.html#view-guidelines) | Engineering principles, Bevy ECS conventions, physics/protocol fidelity rules, and testing standards |
| **Product Specification** | [docs/product-spec.md](docs/product-spec.md) | [`index.html#view-product`](docs/html/index.html#view-product) | Non-technical product vision, user personas, player journeys, milestones, and UX quality bar |
| **Technical Specification** | [docs/technical-spec.md](docs/technical-spec.md) | [`index.html#view-technical`](docs/html/index.html#view-technical) | System architecture, Cargo workspace layout, verified Rust crate audit (Bevy 0.20), protocol/rendering/physics design, and engineering roadmap |

## Vision in Brief

- **True Server Compatibility:** Connect seamlessly to existing ET:Legacy and vanilla `etmain` servers over standard UDP Protocol 84, with exact BSP collision and movement prediction.
- **Modern Lighting, Graphics & Effects (v1.0 Default):** Hybrid PBR + BSP lightmap lighting, real-time dynamic shadows and weapon/explosion lights, upgraded water/atmosphere, `bevy_hanabi` GPU particles, and HDR post-processing—paired with an instant **Competitive/Classic** preset for purists.
- **Modern Engine Foundation:** Built on Rust and Bevy 0.20+ with modern GPU rendering (`wgpu`), crisp spatial audio, native HiDPI/widescreen UI, and first-class Linux, Windows, and macOS (including Apple Silicon) support.
- **Faithful Feel, Zero Compromises:** Preserve W:ET's unmistakable movement physics, strafe-jumping, recoil, timing, and competitive responsiveness—never approximating physics with generic rigid-body engines.
- **Modular & Maintainable:** Decoupled pure-Rust crates for VFS, IBSP v47, models, Q3 shaders, Protocol 84 networking, and `bg_pmove` physics so each subsystem can be tested headlessly against reference servers.

## Legal Notice

ETGold is an independent client implementation and **does not distribute any copyrighted Wolfenstein: Enemy Territory game assets** (`.pk3` files such as `pak0.pk3`, `pak1.pk3`, `pak2.pk3`). Users must supply their own legally obtained W:ET / ET:Legacy data files.
