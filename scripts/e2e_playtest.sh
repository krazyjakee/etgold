#!/usr/bin/env bash
# End-to-End Real Client-to-etlded GUI Playtest Harness (#133):
# 1. Starts a local ephemeral `etlded.x86_64` on 127.0.0.1:<port> with an isolated temp
#    server homepath (and Omni-Bots if installed).
# 2. Launches the real `etgold-client` binary with an isolated temp `+set fs_homepath`,
#    connects to `127.0.0.1:<port>`, executes scripted team/class deploy, movement/firing,
#    screenshot captures (Limbo -> Spawned Gameplay -> Scoreboard), and clean disconnect.
# 3. Verifies captured screenshots are non-blank and fails on any panic, shader compile error,
#    missing stock map VFS asset, netchan/Huffman decode error, or unhandled cgame error.
#
# MANUAL / GPU-REQUIRED: needs a display (X11 / Wayland) and Vulkan/OpenGL GPU.
# Usage: scripts/e2e_playtest.sh [OUT_DIR]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_E2E_MOD:-legacy}"
MAP="${ETGOLD_E2E_MAP:-oasis}"
BOTS="${ETGOLD_E2E_BOTS:-8}"
OMNIBOT_PATH="${ETGOLD_OMNIBOT_PATH:-$ET_DIR/legacy/omni-bot}"
OUT="${1:-$ROOT_DIR/target/e2e-playtest}"
CARGO_PROFILE="${ETGOLD_E2E_CARGO_PROFILE:---release}"
WIDTH="${ETGOLD_E2E_WIDTH:-1280}"
HEIGHT="${ETGOLD_E2E_HEIGHT:-720}"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ -x "$ETLDED" ]] || die "etlded binary not found at $ETLDED (set ETGOLD_ET_DIR / ETGOLD_ETLDED)"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: etgold-client requires a GPU display"

pick_ephemeral_port() {
  if [[ -n "${ETGOLD_PORT:-}" ]]; then
    echo "$ETGOLD_PORT"
    return
  fi
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'
  else
    echo $(( 28000 + (RANDOM % 2000) ))
  fi
}

PORT="$(pick_ephemeral_port)"
SERVER_HOME="$(mktemp -d -t etgold-e2e-server-XXXXXX)"
CLIENT_HOME="$(mktemp -d -t etgold-e2e-client-XXXXXX)"
SERVER_PID=""

cleanup() {
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$SERVER_HOME" "$CLIENT_HOME"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT/shots" "$OUT/logs" "$CLIENT_HOME/$MOD"
cd "$ROOT_DIR"

cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client
cargo build -q $CARGO_PROFILE -p etgold-client-lib --example ab_diff
PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF_BIN="$BIN_DIR/examples/ab_diff"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF_BIN" ]] || die "ab_diff binary not found at $AB_DIFF_BIN"

# 1. Start local ephemeral etlded via scripts/etlded/run_test_server.sh (with Omni-Bots if present).
EXTRA_SERVER_ARGS="+set g_doWarmup 0 +set g_warmup 0 +set timelimit 15"
if [[ -d "$OMNIBOT_PATH" ]]; then
  EXTRA_SERVER_ARGS+=" +set omnibot_enable 1 +set omnibot_path $OMNIBOT_PATH +set bot_minplayers $BOTS"
  echo "==> Omni-Bot detected at $OMNIBOT_PATH (enabling bots)"
else
  echo "==> Omni-Bot not found at $OMNIBOT_PATH (running botless live server)"
fi

SERVER_LOG="$OUT/logs/etlded.log"
ETGOLD_ET_DIR="$ET_DIR" \
ETGOLD_ETLDED="$ETLDED" \
ETGOLD_MOD="$MOD" \
ETGOLD_MAP="$MAP" \
ETGOLD_PORT="$PORT" \
ETGOLD_HOMEPATH="$SERVER_HOME" \
ETGOLD_GAMETYPE="2" \
ETGOLD_EXTRA_ARGS="$EXTRA_SERVER_ARGS" \
  "$ROOT_DIR/scripts/etlded/run_test_server.sh" >"$SERVER_LOG" 2>&1 &
SERVER_PID=$!

echo "==> Waiting for etlded on 127.0.0.1:$PORT (pid=$SERVER_PID)..."
SERVER_READY=0
for _ in $(seq 1 60); do
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    die "etlded exited prematurely (see $SERVER_LOG)"
  fi
  if grep -qE "InitGame|Game Initialization|Opening IP socket|Hitch warning" "$SERVER_LOG" 2>/dev/null; then
    SERVER_READY=1
    break
  fi
  sleep 0.5
done
[[ "$SERVER_READY" == "1" ]] || die "timed out waiting for etlded readiness (see $SERVER_LOG)"
sleep 1

# 2. Write scripted join/deploy/movement/fire/disconnect cfg in isolated CLIENT_HOME.
cat >"$CLIENT_HOME/$MOD/e2e_session.cfg" <<'EOF'
// Automated E2E playtest sequence (#133)
set name "ETGold_E2E"
set cl_allowDownload 0
set s_volume 0
wait 120
team b 0 8
+forward
+attack
wait 20
-attack
-forward
EOF

run_stage() {
  local stage="$1"
  local delay="$2"
  shift 2
  local stage_home="$CLIENT_HOME/$stage"
  mkdir -p "$stage_home/$MOD"
  cp "$CLIENT_HOME/$MOD/e2e_session.cfg" "$stage_home/$MOD/e2e_session.cfg"
  local png="$OUT/shots/${stage}.png"
  local log="$OUT/logs/client_${stage}.log"
  echo "==> E2E stage: $stage"
  timeout --signal=TERM --kill-after=10 90 \
    "$ETGOLD_BIN" \
      --et-dir "$ET_DIR" \
      --preset etgold \
      --width "$WIDTH" \
      --height "$HEIGHT" \
      --screenshot "$png" \
      --screenshot-delay-secs "$delay" \
      +set fs_homepath "$stage_home" \
      +set fs_game "$MOD" \
      +set cl_profile e2e_playtest \
      +set s_volume 0 \
      +connect "127.0.0.1:$PORT" \
      "$@" \
      >"$log" 2>&1 || die "etgold-client failed on E2E stage '$stage' (see $log)"
  [[ -s "$png" ]] || die "E2E stage '$stage' produced no screenshot ($png)"
  # The client must really have joined: a gamestate from etlded, not a menu/offline screenshot.
  grep -q "gamestate received; loading server map" "$log" \
    || die "E2E stage '$stage' never received a gamestate from etlded (see $log)"
  "$AB_DIFF_BIN" assert-not-blank "$png" --max-clear-frac 0.80
}

# Stage A: Connect -> Limbo screen over live server world.
run_stage "01_limbo" "2.5" --screenshot-screen limbo

# Stage B: Connect -> Deploy Allies Soldier (Thompson), move & fire, capture live gameplay HUD.
run_stage "02_gameplay" "3.5" +exec e2e_session.cfg

# Stage C: Connect -> Live Scoreboard overlay over active server match.
run_stage "03_scoreboard" "2.5" --screenshot-screen scoreboard

# 3. Build a contact sheet of the live E2E captures.
"$AB_DIFF_BIN" contact-sheet "$OUT/e2e_contact_sheet.png" --cols 3 --thumb 480 \
  "01_LIMBO=$OUT/shots/01_limbo.png" \
  "02_GAMEPLAY=$OUT/shots/02_gameplay.png" \
  "03_SCOREBOARD=$OUT/shots/03_scoreboard.png"

# 4. Scan client logs for fatal engine/shader/VFS/netchan/Huffman/cgame errors.
ERROR_PATTERN="panicked at|RUST_BACKTRACE|thread '.*' panicked|Failed to compile shader|shader validation|naga.*error|wgpu.*error|failed to load bsp|Can't find map|missing.*pak|huffman.*error|netchan.*error|corrupt.*snapshot|CGameError|unhandled cgame error|OOB disconnect from server|reliable disconnect command|timed out|InvalidNetchan|UnexpectedEof|ERR_DROP"
LOG_FAILURES=0
for log in "$OUT"/logs/client_*.log; do
  if grep -inE "$ERROR_PATTERN" "$log" >"$log.errors" 2>/dev/null; then
    echo "FAIL: error pattern matched in $log:" >&2
    cat "$log.errors" >&2
    LOG_FAILURES=$((LOG_FAILURES + 1))
  else
    rm -f "$log.errors"
  fi
done
if (( LOG_FAILURES > 0 )); then
  die "E2E playtest failed log verification ($LOG_FAILURES log file(s) had errors)"
fi

# 5. The server must have seen the clients enter the game (snapshots flowing, player spawned).
BEGINS=$(grep -c "ClientBegin:" "$SERVER_LOG" || true)
(( BEGINS >= 3 )) || die "etlded logged $BEGINS ClientBegin(s); expected one per E2E stage (see $SERVER_LOG)"

echo "PASS: E2E GUI playtest against etlded (127.0.0.1:$PORT) succeeded with zero errors."
echo "Contact sheet: $OUT/e2e_contact_sheet.png"
