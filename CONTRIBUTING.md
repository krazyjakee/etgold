# Contributing to ETGold

Thank you for your interest in contributing to **ETGold**! Whether you are fixing a protocol edge case, improving rendering, testing dedicated servers, authoring documentation, or reporting a bug, contributions of all sizes are welcome.

Please read our [Code of Conduct](CODE_OF_CONDUCT.md) before participating in issues, pull requests, or [Discussions](https://github.com/krazyjakee/etgold/discussions).

---

## Ways to Contribute

- **Code & Bug Fixes:** Browse open issues labeled [`good first issue`](https://github.com/krazyjakee/etgold/labels/good%20first%20issue) or [`help wanted`](https://github.com/krazyjakee/etgold/labels/help%20wanted).
- **Bug Reports & Parity Testing:** Test ETGold against vanilla `etmain`, ET:Legacy, or `etgold-ded` servers and file a [Bug Report](https://github.com/krazyjakee/etgold/issues/new?template=bug_report.yml).
- **Feature Proposals & Design:** Start a conversation in [GitHub Discussions](https://github.com/krazyjakee/etgold/discussions) or open a [Feature Request](https://github.com/krazyjakee/etgold/issues/new?template=feature_request.yml) before tackling large architectural changes.
- **Documentation & Modding Guides:** Improvements to `docs/`, player guides, server operations docs, and mod authoring docs are always appreciated.
- **Security Issues:** Do **not** open a public issue. Follow [SECURITY.md](SECURITY.md) to submit a private vulnerability report.

---

## Prerequisites

- **Rust:** `1.97.1+` (edition 2024) via [`rustup`](https://rustup.rs/), with `rustfmt` and `clippy` components.
- **Git LFS:** Required (`git lfs install`). Models, images, audio, video, fonts and other binary assets are stored in LFS; see `.gitattributes`, and add new binary types there before committing them.
- **Linux system headers** (Debian / Ubuntu):
  ```bash
  sudo apt-get install -y lld pkg-config libasound2-dev libudev-dev libx11-dev libwayland-dev libxkbcommon-dev
  ```
- **Optional (local playtesting):** An existing Wolfenstein: Enemy Territory or ET:Legacy install (auto-detected at `~/etlegacy`, or pass `--et-dir <path>`), or use ETGold's built-in first-run setup.

---

## Workspace & Crate Architecture

See [docs/assets/architecture.svg](docs/assets/architecture.svg) for a visual overview.

| Crate | Path | Bevy? | Responsibility |
| :--- | :--- | :---: | :--- |
| `etgold-client` | `crates/etgold-client-app` | Yes | Desktop client binary (`etgold-client`), CLI entry point |
| `etgold-client-lib` | `crates/etgold-client` | Yes | Core Bevy 0.20 client: rendering, audio (`bevy_seedling`), particles (`bevy_hanabi`), UI (`bevy_egui` / `bevy_ui`) |
| `etgold-client-capture` | `crates/etgold-client-capture` | Yes | Screenshot/video comparison capture and CLI/task-pool tests |
| `etgold-cvar` | `crates/etgold-cvar` | No | Quake 3 / W:ET cvar and console command engine |
| `etgold-vfs` | `crates/etgold-vfs` | No | Virtual filesystem, PK3 archive reader, strict path containment |
| `etgold-bsp` | `crates/etgold-bsp` | No | IBSP v47 and `.egw` world parsing & collision data |
| `etgold-models` | `crates/etgold-models` | No | MD3 / MDC / MDS / MDM / MDX model and animation parsers |
| `etgold-shader` | `crates/etgold-shader` | No | Quake 3 `.shader` parser and stage compiler |
| `etgold-net` | `crates/etgold-net` | No | Bit-exact Protocol 84 networking (Huffman, netfields, XOR scrambling, `sv_pure`) |
| `etgold-physics` | `crates/etgold-physics` | No | Exact `f32` `bg_pmove` movement and collision traces |
| `etgold-cgame` | `crates/etgold-cgame` | No | Client game state and `ClientEngineApi` / `CGameModule` boundary |
| `etgold-server` | `crates/etgold-server` | No | `etgold-ded` dedicated server engine |
| `etgold-quicdl` | `crates/etgold-quicdl` | No | Built-in QUIC `.pk3` download client & server |
| `etgold-modkit` | `crates/etgold-modkit` | No | World, prop, and `.pk3` mod pack authoring tools |
| `etgold-mirror-pack` | `crates/etgold-mirror-pack` | No | `.pk3` mirror packaging and verification utilities |
| `etgold-update` | `crates/etgold-update` | No | Release update checker and SHA-256 verified base-asset downloader |

---

## Architecture & Quality Rules

CI enforces several strict invariants—please keep these in mind while making changes:

1. **Keep domain crates Bevy-free:** Only `etgold-client`, `etgold-client-lib`, and `etgold-client-capture` may depend on `bevy`. All 13 domain crates must remain completely Bevy-free.
2. **Coordinate space:** Networking, BSP, physics, and `etgold-cgame` stay strictly in **id Tech 3 Z-up** (`glam::Vec3`). Convert to Bevy Y-up only at the render/audio boundary via `crates/etgold-client/src/render/coords.rs` (`(x, y, z) -> (x, z, -y)`).
3. **Wire & physics fidelity:** `etgold-net` must stay bit-exact with ET:Legacy `msg.c` / `files.c`. `etgold-physics` is an exact `f32` `bg_pmove` port—never substitute a generic physics engine. Preserve the `ClientEngineApi` / `CGameModule` boundary in `crates/etgold-cgame/src/engine_api.rs`.
4. **Never commit copyrighted game assets:** `.pk3`, `.bsp`, `.md3`, `.mdm`, `.mdx`, `.dm_84`, `etkey`, and personal `etconfig.cfg` files are excluded via `.gitignore` and must never be committed.
5. **Preserve isolated testing:** Automated tests and scripts must use a temporary isolated `fs_homepath` and never read from or mutate `$HOME/.etgold`.
6. **Robustness & safety:** Untrusted server/community assets and network packets must never panic or OOM—degrade gracefully on malformed or missing inputs. Use `tracing` for logging (no `println!` in library/client code), follow `rustfmt.toml` (`max_width = 100`), and document every `unsafe` block with a `// SAFETY:` comment.
7. **Baseline x86-64 CPU compatibility:** Do not enable compile-time AVX2 / AVX-512 / `target-cpu=native` flags; release builds target 2012-era x86-64 hardware (`x86-64` / `x86-64-v2`).

---

## Local Development Workflow

```bash
# Run the client locally (auto-detects ~/etlegacy if present)
./scripts/run_dev.sh

# Faster incremental dev loop (dynamic Bevy linking + shader hot reload)
./scripts/run_dev.sh --fast

# Launch alongside a local etlded dedicated test server
./scripts/run_dev.sh --server
```

### Running Checks Locally

Formatting, Clippy (`-D warnings`), Bevy-free boundary checks, tests, mod pack builds, and fuzz target compilation all run automatically on every pull request in [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

To run the same quality gate locally before pushing:

```bash
# Format, clippy, unit/integration tests, and Bevy-free boundary checks
./scripts/validate.sh

# Also verify nightly cargo-fuzz targets and seed-corpus replay
./scripts/validate.sh --fuzz
```

---

## Pull Request Process

1. **Fork & branch:** Create a topic branch from `main` (for example, `fix/net-snapshot-bounds` or `feat/hud-minimap`).
2. **Use Conventional Commits:** Write clear commit messages and PR titles such as `feat(net): ...`, `fix(render): ...`, `docs(server): ...`, or `refactor(physics): ...`, referencing any related issues (`Closes #123`).
3. **Keep PRs focused:** Smaller, well-scoped pull requests with tests are much easier to review and merge quickly.
4. **Pass CI & review:** The `main` branch is protected—pull requests require passing CI checks and maintainer review before merging.

---

## Licensing

By contributing to ETGold, you agree that your contributions will be licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)). See [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for third-party notices.
