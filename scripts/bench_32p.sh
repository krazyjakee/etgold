#!/usr/bin/env bash
# 32-Player Combat Performance Benchmark (#133):
# Replays a busy 12-32 player Omni-Bot `.dm_84` demo (or falls back to a live local `etlded`
# Omni-Bot match) through `etgold-client --benchmark-frames <N> --preset enhanced|classic`
# using an isolated temporary `fs_homepath`, logging p50, p95, p99, mean, and min FPS against
# v1.0 product targets (>= 144 FPS Enhanced, >= 250 FPS Classic).
#
# MANUAL / GPU-REQUIRED: needs a display (X11 / Wayland) and Vulkan/OpenGL GPU.
# Usage: scripts/bench_32p.sh [DEMO.dm_84] [OUT_DIR]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
OMNIBOT_PATH="${ETGOLD_OMNIBOT_PATH:-$ET_DIR/legacy/omni-bot}"
DEMO_PATH="${1:-${ETGOLD_BENCH_DEMO:-}}"
OUT="${2:-$ROOT_DIR/target/bench-32p}"
MOD="${ETGOLD_BENCH_MOD:-legacy}"
MAP="${ETGOLD_BENCH_MAP:-oasis}"
BOTS="${ETGOLD_BENCH_BOTS:-24}"
FRAMES="${ETGOLD_BENCH_FRAMES:-600}"
WIDTH="${ETGOLD_BENCH_WIDTH:-1280}"
HEIGHT="${ETGOLD_BENCH_HEIGHT:-720}"
TARGET_ENHANCED_FPS="${ETGOLD_BENCH_TARGET_ENHANCED:-144}"
TARGET_CLASSIC_FPS="${ETGOLD_BENCH_TARGET_CLASSIC:-250}"
STRICT="${ETGOLD_BENCH_STRICT:-0}"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain (set ETGOLD_ET_DIR)"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: benchmark requires a GPU display"

# Auto-discover a recorded reference demo if none was passed explicitly.
if [[ -z "$DEMO_PATH" ]]; then
  first_demo="$(find "$ROOT_DIR/target/reference-demos" -maxdepth 2 -name '*.dm_84' 2>/dev/null | sort | head -n 1 || true)"
  if [[ -n "$first_demo" ]]; then
    DEMO_PATH="$first_demo"
  fi
fi

TMP_HOME="$(mktemp -d -t etgold-bench-client-XXXXXX)"
SERVER_HOME=""
SERVER_PID=""
PORT=""

cleanup() {
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TMP_HOME"
    [[ -n "$SERVER_HOME" ]] && rm -rf "$SERVER_HOME"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT" "$TMP_HOME/$MOD/demos"
cd "$ROOT_DIR"

cargo build -q --release -p etgold-client --bin etgold-client
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/release"
ETGOLD_BIN="$BIN_DIR/etgold-client"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"

MODE_ARGS=()
if [[ -n "$DEMO_PATH" ]]; then
  [[ -f "$DEMO_PATH" ]] || die "demo not found: $DEMO_PATH"
  DEMO_BASENAME="$(basename "$DEMO_PATH")"
  cp "$DEMO_PATH" "$TMP_HOME/$MOD/demos/$DEMO_BASENAME"
  DEMO_NAME="${DEMO_BASENAME%.dm_84}"
  echo "==> Benchmark mode: demo replay ($DEMO_PATH, $FRAMES frames)"
  MODE_ARGS=(+set fs_game "$MOD" +demo "$DEMO_NAME")
elif [[ -x "$ETLDED" ]]; then
  if command -v python3 >/dev/null 2>&1; then
    PORT="$(python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
  else
    PORT=$(( 28200 + (RANDOM % 2000) ))
  fi
  SERVER_HOME="$(mktemp -d -t etgold-bench-server-XXXXXX)"
  EXTRA_ARGS="+set sv_maxclients 32 +set g_doWarmup 0 +set g_warmup 0 +set timelimit 20"
  if [[ -d "$OMNIBOT_PATH" ]]; then
    EXTRA_ARGS+=" +set omnibot_enable 1 +set omnibot_path $OMNIBOT_PATH +set bot_minplayers $BOTS"
  fi
  echo "==> Benchmark mode: live etlded on 127.0.0.1:$PORT ($MAP, $BOTS bots, $FRAMES frames)"
  ETGOLD_ET_DIR="$ET_DIR" \
  ETGOLD_ETLDED="$ETLDED" \
  ETGOLD_MOD="$MOD" \
  ETGOLD_MAP="$MAP" \
  ETGOLD_PORT="$PORT" \
  ETGOLD_HOMEPATH="$SERVER_HOME" \
  ETGOLD_GAMETYPE="2" \
  ETGOLD_EXTRA_ARGS="$EXTRA_ARGS" \
    "$ROOT_DIR/scripts/etlded/run_test_server.sh" >"$OUT/etlded.log" 2>&1 &
  SERVER_PID=$!
  for _ in $(seq 1 60); do
    kill -0 "$SERVER_PID" 2>/dev/null || die "etlded exited early (see $OUT/etlded.log)"
    grep -qE "InitGame|Game Initialization|Opening IP socket" "$OUT/etlded.log" 2>/dev/null && break
    sleep 0.5
  done
  sleep 2
  MODE_ARGS=(+set fs_game "$MOD" +connect "127.0.0.1:$PORT")
else
  echo "==> Benchmark mode: offline map ($MAP, $FRAMES frames; pass a .dm_84 demo for 32p combat load)"
  MODE_ARGS=(--map "$MAP")
fi

json_field() {
  local file="$1"
  local key="$2"
  awk -F'[:, ]+' -v k="\"$key\"" '$2 == k { print $3; exit }' "$file"
}

BELOW_TARGET=0

for preset in enhanced classic; do
  out_json="$OUT/bench_${preset}.json"
  log_file="$OUT/bench_${preset}.log"
  target=$([[ "$preset" == "enhanced" ]] && echo "$TARGET_ENHANCED_FPS" || echo "$TARGET_CLASSIC_FPS")

  echo "==> Running preset=$preset ($FRAMES frames @ ${WIDTH}x${HEIGHT})..."
  timeout --signal=TERM --kill-after=10 180 \
    "$ETGOLD_BIN" \
      --et-dir "$ET_DIR" \
      --preset "$preset" \
      --width "$WIDTH" \
      --height "$HEIGHT" \
      --benchmark-frames "$FRAMES" \
      --benchmark-out "$out_json" \
      +set fs_homepath "$TMP_HOME" \
      +set cl_profile bench_32p \
      +set s_volume 0 \
      "${MODE_ARGS[@]}" \
      >"$log_file" 2>&1 || die "benchmark failed for preset=$preset (see $log_file)"

  [[ -s "$out_json" ]] || die "benchmark JSON missing for preset=$preset ($out_json)"
  p50="$(json_field "$out_json" p50_fps)"
  p95="$(json_field "$out_json" p95_fps)"
  p99="$(json_field "$out_json" p99_fps)"
  mean="$(json_field "$out_json" mean_fps)"
  min="$(json_field "$out_json" min_fps)"

  status="PASS"
  if awk -v val="$p50" -v tgt="$target" 'BEGIN { exit !(val + 0 < tgt + 0) }'; then
    status="BELOW TARGET (< ${target} FPS)"
    BELOW_TARGET=$((BELOW_TARGET + 1))
  fi
  printf "  %-9s | p50=%7s FPS | p95=%7s FPS | p99=%7s FPS | mean=%7s FPS | min=%7s FPS | target>=%s FPS [%s]\n" \
    "$preset" "$p50" "$p95" "$p99" "$mean" "$min" "$target" "$status"
done

echo "Benchmark JSON reports saved in: $OUT"
if [[ "$STRICT" == "1" && "$BELOW_TARGET" -gt 0 ]]; then
  die "Strict benchmark gate failed: $BELOW_TARGET preset(s) below target FPS"
fi
