#!/usr/bin/env bash
# Launch ETGold locally for development, with optional local etlded dedicated server.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"

PROFILE="dev"
WITH_SERVER=0
AUTO_CONNECT=1
AUTO_ET_DIR=1
DEBUG_LOG=0
DRY_RUN=0
HOT_RELOAD=0
FAST_LINK=0
FAST_MODE=0
CRANELIFT=0
SERVER_LOG=""
EXPLICIT_TARGET_DIR=0
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  EXPLICIT_TARGET_DIR=1
fi

CLIENT_ARGS=()
HAS_ET_DIR=0
HAS_MAP=0
HAS_PRESET=0
HAS_CONNECT=0

usage() {
  cat <<'EOF'
Usage: ./scripts/run_dev.sh [script-options] [etgold-client args...]

Launch the ETGold client locally via Cargo with developer-friendly defaults.
Unrecognized flags (such as --et-dir, --map, --preset, --screenshot, +set, +connect)
are forwarded directly to etgold-client.

Script options:
  --release            Build and run with Cargo's release profile (faster 3D FPS)
  --hot-reload         Enable dev-hot-reload (live-reload assets/shaders/*.wgsl on edit)
  --fast-link          Enable dev-fast-link (bevy/dynamic_linking; dev profile only)
  --fast               Shorthand for --fast-link --hot-reload with auto wild/mold linker
                       and an isolated target/dev-fast dir (preserves IDE/default caches)
  --cranelift          Nightly fast loop: Cranelift codegen for workspace crates + LLVM opt=3
                       for Bevy/deps, -Zthreads=8, --fast-link, --hot-reload, wild/mold,
                       and an isolated target/dev-cranelift dir (requires nightly + cranelift)
  --server             Also start a local etlded server (scripts/etlded/run_test_server.sh)
  --with-server        Alias for --server
  --no-connect         With --server, do not auto-pass +connect 127.0.0.1:<port>
  --server-log <path>  Write etlded stdout/stderr to <path> (default: temp file)
  --no-auto-et-dir     Do not auto-pass --et-dir (useful to test the setup wizard)
  -v, --debug-log      Enable debug logging for etgold_* crates
  --dry-run            Print the resolved target dir, binary path, and command(s) without running
  -h, --help           Show this help message
  --                   Forward all remaining arguments verbatim to etgold-client

Environment variables:
  ETGOLD_ET_DIR        Base ET / ET:Legacy install dir (auto-detected at ~/etlegacy if valid)
  ETGOLD_MAP           Default map (--map in offline mode, server map with --server)
  ETGOLD_PRESET        Default visual preset (etgold | classic)
  ETGOLD_PORT          Local etlded UDP port with --server (default: 27969)
  ETGOLD_MOD           Local etlded fs_game mod with --server (default: legacy)
  ETGOLD_SHADER_DIR    Override watched shader folder when --hot-reload is active
  RUST_LOG             Tracing filter (default: info,wgpu=warn,naga=warn)
  RUST_BACKTRACE       Backtrace level (default: 1)
  CARGO_TARGET_DIR     Cargo target directory (default: <repo>/target)

Binary paths:
  This script always builds to: ${CARGO_TARGET_DIR:-<repo>/target}/{debug,release}/etgold-client
  Plain `cargo build` instead uses Cargo's configured target-dir (for example ~/.cargo/config.toml;
  check `cargo metadata --format-version 1 | jq -r .target_directory`). Do not mix the two when
  capturing screenshots or you may run a stale binary.

Examples:
  ./scripts/run_dev.sh
  ./scripts/run_dev.sh --map oasis --preset etgold
  ./scripts/run_dev.sh --hot-reload --fast-link --map oasis
  ./scripts/run_dev.sh --release --map goldrush
  ./scripts/run_dev.sh --server
  ETGOLD_MAP=radar ./scripts/run_dev.sh --server --release +set name DevPlayer
  ./scripts/run_dev.sh --no-auto-et-dir
EOF
}

record_client_arg() {
  local arg="$1"
  case "$arg" in
    --et-dir) HAS_ET_DIR=1 ;;
    --map) HAS_MAP=1 ;;
    --preset) HAS_PRESET=1 ;;
    +connect) HAS_CONNECT=1 ;;
  esac
  CLIENT_ARGS+=("$arg")
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --release)
      PROFILE="release"
      shift
      ;;
    --hot-reload)
      HOT_RELOAD=1
      shift
      ;;
    --fast-link)
      FAST_LINK=1
      shift
      ;;
    --fast)
      FAST_MODE=1
      FAST_LINK=1
      HOT_RELOAD=1
      shift
      ;;
    --cranelift)
      CRANELIFT=1
      FAST_MODE=1
      FAST_LINK=1
      HOT_RELOAD=1
      shift
      ;;
    --server|--with-server)
      WITH_SERVER=1
      shift
      ;;
    --no-connect)
      AUTO_CONNECT=0
      shift
      ;;
    --server-log)
      if [[ $# -lt 2 ]]; then
        echo "ERROR: --server-log requires a file path" >&2
        exit 2
      fi
      SERVER_LOG="$2"
      shift 2
      ;;
    --no-auto-et-dir)
      AUTO_ET_DIR=0
      shift
      ;;
    -v|--debug-log)
      DEBUG_LOG=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --)
      shift
      while [[ $# -gt 0 ]]; do
        record_client_arg "$1"
        shift
      done
      ;;
    *)
      record_client_arg "$1"
      shift
      ;;
  esac
done

# Resolve logging & backtrace defaults.
if [[ "$DEBUG_LOG" -eq 1 && -z "${RUST_LOG:-}" ]]; then
  export RUST_LOG="info,wgpu=warn,naga=warn,etgold_client=debug,etgold_net=debug,etgold_cgame=debug,etgold_physics=debug,etgold_shader=debug"
else
  export RUST_LOG="${RUST_LOG:-info,wgpu=warn,naga=warn}"
fi
export RUST_BACKTRACE="${RUST_BACKTRACE:-1}"

# Resolve ET data directory if not already passed on CLI.
RESOLVED_ET_DIR=""
if [[ "$HAS_ET_DIR" -eq 0 && "$AUTO_ET_DIR" -eq 1 ]]; then
  if [[ -n "${ETGOLD_ET_DIR:-}" ]]; then
    RESOLVED_ET_DIR="$ETGOLD_ET_DIR"
  elif [[ -f "$HOME/etlegacy/etmain/pak0.pk3" ]]; then
    RESOLVED_ET_DIR="$HOME/etlegacy"
  fi
fi

# Build final client argument list (auto-detected defaults first, then user args).
FINAL_CLIENT_ARGS=()
if [[ -n "$RESOLVED_ET_DIR" ]]; then
  FINAL_CLIENT_ARGS+=(--et-dir "$RESOLVED_ET_DIR")
fi
if [[ "$WITH_SERVER" -eq 0 && "$HAS_MAP" -eq 0 && -n "${ETGOLD_MAP:-}" ]]; then
  FINAL_CLIENT_ARGS+=(--map "$ETGOLD_MAP")
fi
if [[ "$HAS_PRESET" -eq 0 && -n "${ETGOLD_PRESET:-}" ]]; then
  FINAL_CLIENT_ARGS+=(--preset "$ETGOLD_PRESET")
fi

SERVER_PORT="${ETGOLD_PORT:-27969}"
if [[ "$WITH_SERVER" -eq 1 && "$AUTO_CONNECT" -eq 1 && "$HAS_CONNECT" -eq 0 ]]; then
  FINAL_CLIENT_ARGS+=(+connect "127.0.0.1:${SERVER_PORT}")
fi
if [[ "${#CLIENT_ARGS[@]}" -gt 0 ]]; then
  FINAL_CLIENT_ARGS+=("${CLIENT_ARGS[@]}")
fi

if [[ "$FAST_LINK" -eq 1 && "$PROFILE" == "release" ]]; then
  echo "ERROR: --fast-link/--fast/--cranelift are for dev builds only; omit --release" >&2
  exit 2
fi

if [[ "$EXPLICIT_TARGET_DIR" -eq 0 ]]; then
  if [[ "$CRANELIFT" -eq 1 ]]; then
    TARGET_DIR="$ROOT_DIR/target/dev-cranelift"
  elif [[ "$FAST_MODE" -eq 1 ]]; then
    TARGET_DIR="$ROOT_DIR/target/dev-fast"
  fi
fi

# Optional fast linker auto-detection for --fast / --cranelift on Linux x86_64.
EXTRA_RUSTFLAGS=()
EXTRA_CARGO_ENV=()
CARGO_TOOLCHAIN=()
EXTRA_CARGO_ARGS=()

if [[ "$FAST_MODE" -eq 1 && "$(uname -s)" == "Linux" && "$(uname -m)" == "x86_64" ]]; then
  if command -v clang >/dev/null 2>&1; then
    if command -v wild >/dev/null 2>&1; then
      EXTRA_CARGO_ENV+=(CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang)
      EXTRA_RUSTFLAGS+=(-Clinker-features=-lld "-Clink-arg=--ld-path=$(command -v wild)")
    elif command -v mold >/dev/null 2>&1; then
      EXTRA_CARGO_ENV+=(CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang)
      EXTRA_RUSTFLAGS+=(-Clinker-features=-lld "-Clink-arg=--ld-path=$(command -v mold)")
    fi
  fi
fi

if [[ "$CRANELIFT" -eq 1 ]]; then
  if ! rustup toolchain list 2>/dev/null | grep -q '^nightly'; then
    echo "ERROR: --cranelift requires the nightly toolchain: rustup toolchain install nightly" >&2
    exit 2
  fi
  if ! rustup component list --toolchain nightly --installed 2>/dev/null | grep -q 'rustc-codegen-cranelift'; then
    echo "ERROR: --cranelift requires rustc-codegen-cranelift: rustup component add --toolchain nightly rustc-codegen-cranelift" >&2
    exit 2
  fi
  CARGO_TOOLCHAIN=(+nightly)
  EXTRA_RUSTFLAGS+=("-Zthreads=${ETGOLD_RUSTC_THREADS:-8}")
  EXTRA_CARGO_ARGS+=(
    -Z codegen-backend
    --config 'profile.dev.codegen-backend="cranelift"'
    --config 'profile.dev.opt-level=0'
    --config 'profile.dev.debug=0'
    --config 'profile.dev.package."*".codegen-backend="llvm"'
  )
fi

if [[ "${#EXTRA_RUSTFLAGS[@]}" -gt 0 ]]; then
  JOINED_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-}"
  for flag in "${EXTRA_RUSTFLAGS[@]}"; do
    JOINED_RUSTFLAGS="${JOINED_RUSTFLAGS:+$JOINED_RUSTFLAGS }$flag"
  done
  EXTRA_CARGO_ENV+=(CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="$JOINED_RUSTFLAGS")
fi

FEATURES=()
if [[ "$HOT_RELOAD" -eq 1 ]]; then
  FEATURES+=(dev-hot-reload)
fi
if [[ "$FAST_LINK" -eq 1 ]]; then
  FEATURES+=(dev-fast-link)
fi
FEATURES_CSV=""
if [[ "${#FEATURES[@]}" -gt 0 ]]; then
  FEATURES_CSV="$(IFS=,; echo "${FEATURES[*]}")"
fi

PROFILE_SUBDIR="debug"
if [[ "$PROFILE" == "release" ]]; then
  PROFILE_SUBDIR="release"
fi
BINARY_PATH="${TARGET_DIR}/${PROFILE_SUBDIR}/etgold-client"

CARGO_FLAGS=(-p etgold-client --target-dir "$TARGET_DIR")
if [[ "$PROFILE" == "release" ]]; then
  CARGO_FLAGS=(--release "${CARGO_FLAGS[@]}")
fi
if [[ -n "$FEATURES_CSV" ]]; then
  CARGO_FLAGS+=(--features "$FEATURES_CSV")
fi
if [[ "${#EXTRA_CARGO_ARGS[@]}" -gt 0 ]]; then
  CARGO_FLAGS+=("${EXTRA_CARGO_ARGS[@]}")
fi

run_cargo() {
  if [[ "${#EXTRA_CARGO_ENV[@]}" -gt 0 ]]; then
    env "${EXTRA_CARGO_ENV[@]}" cargo "${CARGO_TOOLCHAIN[@]}" "$@"
  else
    cargo "${CARGO_TOOLCHAIN[@]}" "$@"
  fi
}

print_cmd() {
  if [[ "${#EXTRA_CARGO_ENV[@]}" -gt 0 ]]; then
    printf '%q ' env "${EXTRA_CARGO_ENV[@]}"
  fi
  printf '%q ' cargo "${CARGO_TOOLCHAIN[@]}" "$@"
  printf '\n'
}

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "RUST_LOG=$RUST_LOG"
  echo "RUST_BACKTRACE=$RUST_BACKTRACE"
  echo "Target:  $TARGET_DIR"
  echo "Binary:  $BINARY_PATH"
  if [[ -n "$FEATURES_CSV" ]]; then
    echo "Features: $FEATURES_CSV"
  fi
  if [[ "$WITH_SERVER" -eq 1 ]]; then
    echo "Server: $ROOT_DIR/scripts/etlded/run_test_server.sh (port=$SERVER_PORT, mod=${ETGOLD_MOD:-legacy}, map=${ETGOLD_MAP:-oasis})"
    printf 'Build:  '
    print_cmd build "${CARGO_FLAGS[@]}"
  fi
  printf 'Run:    '
  if [[ "${#FINAL_CLIENT_ARGS[@]}" -gt 0 ]]; then
    print_cmd run "${CARGO_FLAGS[@]}" -- "${FINAL_CLIENT_ARGS[@]}"
  else
    print_cmd run "${CARGO_FLAGS[@]}"
  fi
  exit 0
fi

cd "$ROOT_DIR"

echo "==> Target dir: $TARGET_DIR"
echo "==> Binary:     $BINARY_PATH"
if [[ -n "$FEATURES_CSV" ]]; then
  echo "==> Features:   $FEATURES_CSV"
fi

if [[ "$WITH_SERVER" -eq 0 ]]; then
  if [[ "${#FINAL_CLIENT_ARGS[@]}" -gt 0 ]]; then
    if [[ "${#EXTRA_CARGO_ENV[@]}" -gt 0 ]]; then
      exec env "${EXTRA_CARGO_ENV[@]}" cargo "${CARGO_TOOLCHAIN[@]}" run "${CARGO_FLAGS[@]}" -- "${FINAL_CLIENT_ARGS[@]}"
    else
      exec cargo "${CARGO_TOOLCHAIN[@]}" run "${CARGO_FLAGS[@]}" -- "${FINAL_CLIENT_ARGS[@]}"
    fi
  else
    if [[ "${#EXTRA_CARGO_ENV[@]}" -gt 0 ]]; then
      exec env "${EXTRA_CARGO_ENV[@]}" cargo "${CARGO_TOOLCHAIN[@]}" run "${CARGO_FLAGS[@]}"
    else
      exec cargo "${CARGO_TOOLCHAIN[@]}" run "${CARGO_FLAGS[@]}"
    fi
  fi
fi

# --server mode: build client first so etlded only runs while the client is active.
SERVER_SCRIPT="$ROOT_DIR/scripts/etlded/run_test_server.sh"
if [[ ! -x "$SERVER_SCRIPT" ]]; then
  echo "ERROR: Server helper not found or not executable: $SERVER_SCRIPT" >&2
  exit 1
fi

echo "==> Building etgold-client ($PROFILE)..."
run_cargo build "${CARGO_FLAGS[@]}"

CREATED_HOMEPATH=0
if [[ -z "${ETGOLD_HOMEPATH:-}" ]]; then
  ETGOLD_HOMEPATH="$(mktemp -d -t etgold-dev-etlded-XXXXXX)"
  export ETGOLD_HOMEPATH
  CREATED_HOMEPATH=1
fi

if [[ -z "$SERVER_LOG" ]]; then
  SERVER_LOG="$(mktemp -t etgold-dev-etlded-XXXXXX.log)"
fi

SERVER_PID=""
cleanup() {
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "==> Stopping local etlded (pid $SERVER_PID)..."
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ "$CREATED_HOMEPATH" -eq 1 && -z "${ETGOLD_KEEP_HOMEPATH:-}" && -d "${ETGOLD_HOMEPATH:-}" ]]; then
    rm -rf "$ETGOLD_HOMEPATH"
  fi
}
trap cleanup EXIT INT TERM

echo "==> Starting local etlded on 127.0.0.1:${SERVER_PORT} (log: $SERVER_LOG)"
ETGOLD_PORT="$SERVER_PORT" "$SERVER_SCRIPT" >"$SERVER_LOG" 2>&1 &
SERVER_PID=$!

# Wait briefly for etlded to bind its UDP port (or fail fast if it exits).
port_listening() {
  if command -v ss >/dev/null 2>&1; then
    ss -H -lun "sport = :${SERVER_PORT}" 2>/dev/null | grep -q .
  elif command -v lsof >/dev/null 2>&1; then
    lsof -nP -iUDP:"${SERVER_PORT}" >/dev/null 2>&1
  else
    return 2
  fi
}

ready=0
for i in $(seq 1 50); do
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "ERROR: Local etlded exited prematurely. Last log lines:" >&2
    tail -n 30 "$SERVER_LOG" >&2 || true
    exit 1
  fi
  port_rc=0
  port_listening || port_rc=$?
  if [[ "$port_rc" -eq 0 ]]; then
    ready=1
    break
  elif [[ "$port_rc" -eq 2 && "$i" -ge 8 ]]; then
    ready=1
    break
  fi
  sleep 0.2
done

if [[ "$ready" -eq 0 ]]; then
  echo "WARNING: Timed out waiting for UDP port ${SERVER_PORT}; launching client anyway (see $SERVER_LOG)" >&2
fi

echo "==> Launching etgold-client..."
if [[ "${#FINAL_CLIENT_ARGS[@]}" -gt 0 ]]; then
  run_cargo run "${CARGO_FLAGS[@]}" -- "${FINAL_CLIENT_ARGS[@]}"
else
  run_cargo run "${CARGO_FLAGS[@]}"
fi
