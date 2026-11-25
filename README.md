# ETGold

**ETGold** is a modern, clean-architecture [Wolfenstein: Enemy Territory](https://www.etlegacy.com/) game client built in **Rust** and **Bevy**, designed to connect to and play on real Enemy Territory (Protocol 84 / ET 2.60b & ET:Legacy) servers.

> **Project Status:** Design & Architecture Phase

## Documentation

| Document | Purpose |
| :--- | :--- |
| [Mission Statement](docs/mission-statement.md) | Why ETGold exists, core values, scope boundaries, and licensing posture |
| [Design Guidelines](docs/design-guidelines.md) | Engineering principles, Bevy ECS conventions, physics/protocol fidelity rules, and testing standards |
| [Product Specification](docs/product-spec.md) | Non-technical product vision, user personas, player journeys, milestones, and UX quality bar |
| [Technical Specification](docs/technical-spec.md) | System architecture, Cargo workspace layout, verified Rust crate audit (Bevy 0.20), protocol/rendering/physics design, and engineering roadmap |

## Vision in Brief

- **True Server Compatibility:** Connect seamlessly to existing ET:Legacy and vanilla `etmain` servers over standard UDP Protocol 84, with exact BSP collision and movement prediction.
- **Modern Engine Foundation:** Built on Rust and Bevy 0.20+ with modern GPU rendering (`wgpu`), crisp spatial audio, native HiDPI/widescreen UI, and first-class Linux, Windows, and macOS (including Apple Silicon) support.
- **Faithful Feel, Zero Compromises:** Preserve W:ET's unmistakable movement physics, strafe-jumping, recoil, timing, and competitive responsiveness—never approximating physics with generic rigid-body engines.
- **Modular & Maintainable:** Decoupled pure-Rust crates for VFS, IBSP v47, models, Q3 shaders, Protocol 84 networking, and `bg_pmove` physics so each subsystem can be tested headlessly against reference servers.

## Legal Notice

ETGold is an independent client implementation and **does not distribute any copyrighted Wolfenstein: Enemy Territory game assets** (`.pk3` files such as `pak0.pk3`, `pak1.pk3`, `pak2.pk3`). Users must supply their own legally obtained W:ET / ET:Legacy data files.
