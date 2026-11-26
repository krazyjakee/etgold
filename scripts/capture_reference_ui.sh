#!/usr/bin/env bash
# Capture reference screenshots of original Wolfenstein: Enemy Territory (stock `etmain` mode)
# UI screens using the local reference client (`etl.x86_64` + `etlded.x86_64`) with an isolated
# temporary `fs_homepath`, for side-by-side UI/HUD/font parity comparison (#326).
#
# Usage:
#   scripts/capture_reference_ui.sh [output_dir]
#
# Output defaults to `target/reference-ui` (git-ignored). NEVER commit captured screenshots or
# retail W:ET assets into the repository.
#
# Requirements:
#   - Local W:ET / ET:Legacy install at ETGOLD_ET_DIR (default: ~/etlegacy) with `etmain/pak0.pk3`
#   - Active display (`DISPLAY` or `WAYLAND_DISPLAY`, or run under `xvfb-run`)
#   - Optional: `convert` (ImageMagick) or `python3` + Pillow to convert `.tga` captures to `.png`
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
PORT="${ETGOLD_REF_UI_PORT:-27978}"
MAP="${ETGOLD_REF_UI_MAP:-goldrush}"
WIDTH="${ETGOLD_REF_UI_WIDTH:-1280}"
HEIGHT="${ETGOLD_REF_UI_HEIGHT:-720}"
OUT_DIR="${1:-$ROOT_DIR/target/reference-ui}"

die() { echo "ERROR: $*" >&2; exit 1; }

[[ -x "$ETL" ]] || die "etl client not found at $ETL (set ETGOLD_ET_DIR / ETGOLD_ETL)"
[[ -x "$ETLDED" ]] || die "etlded server not found at $ETLDED (set ETGOLD_ETLDED)"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || \
  die "no DISPLAY / WAYLAND_DISPLAY (try: xvfb-run -s '-screen 0 ${WIDTH}x${HEIGHT}x24' $0)"

mkdir -p "$OUT_DIR"

HOME_TMP="$(mktemp -d -t etgold-ref-ui-XXXXXX)"
SERVER_PID=""
CLIENT_PID=""

stop_pid() {
  local pid="$1"
  [[ -n "$pid" ]] || return 0
  kill -TERM "$pid" 2>/dev/null || return 0
  for _ in $(seq 1 15); do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.5
  done
  kill -KILL "$pid" 2>/dev/null || true
}

cleanup() {
  stop_pid "$CLIENT_PID"
  stop_pid "$SERVER_PID"
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" && -d "$HOME_TMP" ]]; then
    rm -rf "$HOME_TMP"
  fi
}
trap cleanup EXIT

mkdir -p "$HOME_TMP/sv/etmain" "$HOME_TMP/cl/etmain"

# Base stock etmain visual config (isolated from user's real homepath).
cat >"$HOME_TMP/cl/etmain/ref_base.cfg" <<EOF
set r_fullscreen 0
set r_mode -1
set r_customwidth $WIDTH
set r_customheight $HEIGHT
set com_maxfps 60
set s_volume 0
set com_introplayed 1
set cg_draw2D 1
set cg_drawCompass 1
set cg_drawReinforcementTime 1
set cg_drawFPS 0
EOF

# Phase 1: Front-end menus (Main Menu, Server Browser, Options).
cat >"$HOME_TMP/cl/etmain/ref_frontend.cfg" <<'EOF'
exec ref_base.cfg
wait 180
screenshot 01_main_menu
wait 30
ui_menu playonline
wait 120
screenshot 02_server_browser
wait 30
ui_menu options
wait 90
screenshot 03_options
wait 30
quit
EOF

echo "==> Phase 1: capturing stock etmain front-end UI ($WIDTH x $HEIGHT)"
"$ETL" \
  +set fs_basepath "$ET_DIR" \
  +set fs_homepath "$HOME_TMP/cl" \
  +set fs_game etmain \
  +exec ref_frontend.cfg \
  >"$HOME_TMP/etl_frontend.log" 2>&1 &
CLIENT_PID=$!
wait "$CLIENT_PID" || true
CLIENT_PID=""

# Phase 2: Dedicated stock etmain server + in-game UI captures.
cat >"$HOME_TMP/sv/etmain/ref_server.cfg" <<EOF
set g_gametype 2
set sv_pure 0
set g_warmup 5
set g_doWarmup 0
set timelimit 20
EOF

mkfifo "$HOME_TMP/sv.cmd"
"$ETLDED" \
  +set fs_basepath "$ET_DIR" \
  +set fs_homepath "$HOME_TMP/sv" \
  +set fs_game etmain \
  +set net_ip 127.0.0.1 \
  +set net_port "$PORT" \
  +exec ref_server.cfg \
  +map "$MAP" \
  <"$HOME_TMP/sv.cmd" >"$HOME_TMP/etlded.log" 2>&1 &
SERVER_PID=$!
exec {svcmd}>"$HOME_TMP/sv.cmd"
sleep 4

cat >"$HOME_TMP/cl/etmain/ref_ingame.cfg" <<EOF
exec ref_base.cfg
connect 127.0.0.1:$PORT
wait 40
screenshot 04_connecting_loadpanel
wait 220
screenshot 05_spectator_hud
wait 40
openlimbomenu
wait 60
screenshot 06_limbo_menu
wait 30
openlimbomenu
wait 30
team b 1 8
wait 180
screenshot 07_ingame_hud_alive
wait 30
+scores
wait 45
screenshot 08_tab_scoreboard
-scores
wait 30
togglemenu
wait 45
screenshot 09_pause_menu
togglemenu
wait 30
EOF

echo "==> Phase 2: capturing stock etmain in-game UI on $MAP"
"$ETL" \
  +set fs_basepath "$ET_DIR" \
  +set fs_homepath "$HOME_TMP/cl" \
  +set fs_game etmain \
  +exec ref_ingame.cfg \
  >"$HOME_TMP/etl_ingame.log" 2>&1 &
CLIENT_PID=$!

# Let scripted in-game captures finish, then trigger intermission debriefing.
sleep 18
echo "timelimit 1" >&"$svcmd" || true
sleep 6

# Stop client & server cleanly.
stop_pid "$CLIENT_PID"
CLIENT_PID=""
stop_pid "$SERVER_PID"
SERVER_PID=""
exec {svcmd}>&-

count=0
while IFS= read -r -d '' shot; do
  base="$(basename "$shot")"
  cp "$shot" "$OUT_DIR/$base"
  count=$(( count + 1 ))
done < <(find "$HOME_TMP/cl/etmain/screenshots" -type f \( -name '*.tga' -o -name '*.jpg' -o -name '*.png' \) -print0 2>/dev/null)

# Optional TGA -> PNG conversion for convenient viewing.
if command -v python3 >/dev/null 2>&1; then
  python3 - "$OUT_DIR" <<'PY' 2>/dev/null || true
import pathlib, sys
try:
    from PIL import Image
except ImportError:
    sys.exit(0)
out = pathlib.Path(sys.argv[1])
for tga in sorted(out.glob("*.tga")):
    Image.open(tga).save(tga.with_suffix(".png"))
PY
fi

echo "==> Captured $count reference UI screenshot(s) into $OUT_DIR"
ls -la "$OUT_DIR"
