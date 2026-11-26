# Contributing to ETGold

Thank you for your interest in contributing to **ETGold**!

## Architecture Rules

1. **Keep domain crates Bevy-free:** `etgold-cvar`, `etgold-vfs`, `etgold-bsp`, `etgold-models`, `etgold-shader`, `etgold-net`, `etgold-physics`, `etgold-cgame`, `etgold-update`, and `etgold-mirror-pack` must never depend on `bevy`. All rendering, audio, windowing, and UI code lives in `etgold-client`.
2. **Never commit proprietary game assets:** `.pk3`, `.bsp`, `.md3`, `.mdm`, `.mdx`, `.dm_84`, `etkey`, and personal `etconfig.cfg` files are strictly excluded via `.gitignore`.
3. **Preserve isolated testing:** Automated tests and scripts must always use a temporary isolated `fs_homepath` and never mutate the developer's personal home directory.

## Development Workflow

```bash
# Run client locally (auto-detects ~/etlegacy if present)
./scripts/run_dev.sh

# Quality gates (required before opening a PR)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Same gates, faster: dedicated target dir, lld when installed, cargo-nextest when installed.
# Add --fuzz for the fuzz build + seed corpus, --live for the live etlded suites.
scripts/validate.sh
```

GUI checks (`scripts/e2e_playtest.sh`, `scripts/visual_ab/capture_classic_ab.sh`) build a
thin-LTO release binary by default; set `ETGOLD_E2E_CARGO_PROFILE=--profile=dev` /
`ETGOLD_AB_CARGO_PROFILE=--profile=dev` for much faster local iterations.

See [docs/design-guidelines.md](docs/design-guidelines.md) and [docs/testing-live-harness.md](docs/testing-live-harness.md) for engineering conventions and live `etlded` testing instructions.
