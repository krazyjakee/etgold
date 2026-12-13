#!/usr/bin/env bash
# Local quality gate: the same checks as CI (.github/workflows/ci.yml), tuned for fast reruns.
#
#   scripts/validate.sh            fmt, clippy -D warnings, tests (nextest when installed), Bevy-free check
#   scripts/validate.sh --fuzz     ... plus `cargo +nightly fuzz build` and a seed-corpus replay
#   scripts/validate.sh --live     ... plus the live etlded suites (needs ~/etlegacy or ETGOLD_ET_DIR)
#
# Speedups versus plain `cargo test`:
# - a dedicated target dir (ETGOLD_VALIDATE_TARGET_DIR, default target/validate) so editor/IDE
#   builds with other flags don't invalidate it;
# - `[profile.ci]` (`opt-level = 0`, `debug = 0` for workspace and deps) avoids `opt-level = 3`
#   dependency builds for headless tests (~2.4x faster cold, ~1.7x faster warm);
# - uses rustc's built-in `rust-lld` default on x86_64 Linux (faster than external `ld.lld` and
#   avoids RUSTFLAGS cache invalidation);
# - cargo-nextest runs test binaries in parallel when installed (falls back to `cargo test`).
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"
export CARGO_TARGET_DIR="${ETGOLD_VALIDATE_TARGET_DIR:-$ROOT_DIR/target/validate}"
export ETGOLD_NO_UPDATE=1
FUZZ=0; LIVE=0
for arg in "$@"; do
  case "$arg" in
    --fuzz) FUZZ=1 ;;
    --live) LIVE=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done
step() { printf '\n==> %s\n' "$*"; }
step "cargo fmt --check"
cargo fmt --all -- --check
step "cargo clippy -D warnings"
cargo clippy --workspace --all-targets -- -D warnings
step "tests"
if cargo nextest --version >/dev/null 2>&1; then
  cargo nextest run --cargo-profile ci --workspace --no-fail-fast
  cargo test --profile ci --workspace --exclude etgold-client --exclude etgold-client-lib --exclude etgold-client-capture --doc
else
  cargo test --profile ci --workspace --no-fail-fast
fi
step "Bevy-free domain crates"
for crate in etgold-cvar etgold-vfs etgold-bsp etgold-nav etgold-models etgold-shader etgold-net etgold-physics etgold-cgame etgold-update etgold-mirror-pack etgold-modkit etgold-server etgold-quicdl etgold-bridge32; do
  if cargo tree -p "$crate" | grep -q "bevy "; then
    echo "ERROR: $crate must not depend on bevy" >&2
    exit 1
  fi
done
if (( FUZZ )); then
  step "fuzz build + seed corpus"
  (cd fuzz && cargo fmt -- --check && cargo +nightly fuzz build && \
    cargo +nightly fuzz run fuzz_net_packets corpus/fuzz_net_packets -- -runs=0 && \
    cargo +nightly fuzz run fuzz_etgfx corpus/fuzz_etgfx -- -runs=0)
fi
if (( LIVE )); then
  step "live etlded suites"
  ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-net --test protocol_integration --test live_download -- --test-threads=1
  ETGOLD_REQUIRE_LIVE=1 cargo test -p etgold-cgame --test live_etlded -- --test-threads=1
fi
step "all checks passed"
