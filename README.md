# ETGold

**ETGold** is a modern, clean-architecture [Wolfenstein: Enemy Territory](https://www.etlegacy.com/) game client built in **Rust** and **Bevy**, designed to connect to and play on real Enemy Territory (Protocol 84 / ET 2.60b & ET:Legacy) servers.

> **Project Status:** Design & Architecture Phase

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
