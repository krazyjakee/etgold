#!/usr/bin/env bash
# Capture reference screenshots of original Wolfenstein: Enemy Territory / ET:Legacy UI screens
# using the local reference client (`etl.x86_64` + `etlded.x86_64`) with an isolated temporary
# `fs_homepath`, for side-by-side UI/HUD/font/color parity comparison (#326).
#
# Usage:
#   scripts/capture_reference_ui.sh [output_dir]
#
# Output defaults to `target/reference-ui` (git-ignored). NEVER commit captured screenshots or
# retail W:ET assets into the repository.
#
# Requirements:
#   - Local W:ET / ET:Legacy install at ETGOLD_ET_DIR (default: ~/etlegacy) with `etmain/pak0.pk3`
#     and `legacy/legacy_*.pk3` (64-bit `etl.x86_64` requires `fs_game legacy` because stock
#     `etmain` only ships 32-bit `ui.mp.i386.so`)
#   - Active display (`DISPLAY` or `WAYLAND_DISPLAY`, or run under `xvfb-run`)
#   - Optional: `xdotool` + `import` (ImageMagick) for zero-overlap front-end & pause-menu captures
#   - Optional: `python3` + Pillow to convert `.tga` captures to `.png`
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_REF_UI_MOD:-legacy}"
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
    sleep 0.3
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

# Seed isolated temporary profile so ET:Legacy boots straight to the Main Menu instead of the
# initial profile creation wizard.
for m in "$MOD" etmain; do
  mkdir -p "$HOME_TMP/cl/$m/profiles/ref"
  printf '"ref"' >"$HOME_TMP/cl/$m/profiles/defaultprofile.dat"
  printf '""' >"$HOME_TMP/cl/$m/profiles/profile.dat"
  cat >"$HOME_TMP/cl/$m/profiles/ref/etconfig.cfg" <<EOF
seta name "ETPlayer"
seta r_fullscreen "0"
seta r_mode "-1"
seta r_customwidth "$WIDTH"
seta r_customheight "$HEIGHT"
seta r_gamma "1.3"
seta com_maxfps "60"
seta s_volume "0"
seta com_introplayed "1"
seta in_nograb "1"
seta cg_draw2D "1"
seta cg_drawCompass "1"
seta cg_drawReinforcementTime "1"
seta cg_drawFPS "0"
seta cg_popupLimboMenu "0"
EOF
done
mkdir -p "$HOME_TMP/sv/$MOD"

wait_window() {
  local pid="$1" wid=""
  for _ in $(seq 1 40); do
    wid="$(xdotool search --pid "$pid" --onlyvisible 2>/dev/null | head -n 1 || true)"
    if [[ -n "$wid" ]]; then echo "$wid"; return 0; fi
    sleep 0.25
  done
  return 1
}

# Phase 1: Front-end menus (Main Menu, Server Browser, Host, Options/System/Controls/View, Profile, Quit).
echo "==> Phase 1: capturing $MOD front-end UI ($WIDTH x $HEIGHT)"
if command -v xdotool >/dev/null 2>&1 && command -v import >/dev/null 2>&1; then
  "$ETL" \
    +set fs_basepath "$ET_DIR" \
    +set fs_homepath "$HOME_TMP/cl" \
    +set fs_game "$MOD" \
    +set com_introplayed 1 \
    +set in_nograb 1 \
    +set r_fullscreen 0 \
    +set r_mode -1 \
    +set r_customwidth "$WIDTH" \
    +set r_customheight "$HEIGHT" \
    +set s_volume 0 \
    >"$HOME_TMP/etl_frontend.log" 2>&1 &
  CLIENT_PID=$!

  if WID="$(wait_window "$CLIENT_PID")"; then
    sleep 2.2
    xdotool windowactivate --sync "$WID" 2>/dev/null || true
    sleep 0.4
    snap_win() { sleep 0.5; import -window "$WID" "$OUT_DIR/$1.png"; }
    send_key() { xdotool key --window "$WID" "$1"; sleep 0.65; }

    snap_win "01_main_menu"
    send_key a; sleep 2.0; snap_win "02_server_browser"; send_key Escape
    send_key h; snap_win "03_host_game"; send_key Escape
    send_key o; snap_win "04_options"
    send_key s; snap_win "05_options_system"; send_key Escape
    send_key c; snap_win "06_options_controls"; send_key Escape
    send_key v; snap_win "07_options_hud"; send_key Escape
    send_key Escape
    send_key f; snap_win "08_profile"; send_key Escape
    send_key x; snap_win "09_quit"
  fi
  stop_pid "$CLIENT_PID"
  CLIENT_PID=""
else
  cat >"$HOME_TMP/cl/$MOD/ref_frontend.cfg" <<'EOF'
set developer 1
wait 90
screenshot 01_main_menu
wait 20
show_menu playonline
wait 90
screenshot 02_server_browser
wait 20
toggleconsole
wait 30
screenshot 10_console
wait 20
quit
EOF
  timeout --signal=TERM --kill-after=10 60 \
    "$ETL" \
      +set fs_basepath "$ET_DIR" \
      +set fs_homepath "$HOME_TMP/cl" \
      +set fs_game "$MOD" \
      +set developer 1 \
      +set com_introplayed 1 \
      +set r_fullscreen 0 \
      +set r_mode -1 \
      +set r_customwidth "$WIDTH" \
      +set r_customheight "$HEIGHT" \
      +set s_volume 0 \
      +wait 60 \
      +exec ref_frontend.cfg \
      >"$HOME_TMP/etl_frontend.log" 2>&1 || true
fi

# Phase 2: Dedicated server + in-game UI captures (Loading, Spectator, Limbo, HUD, Scoreboard, Pause).
cat >"$HOME_TMP/sv/$MOD/ref_server.cfg" <<EOF
set g_gametype 2
set sv_pure 0
set g_warmup 5
set g_doWarmup 0
set timelimit 20
EOF

"$ETLDED" \
  +set fs_basepath "$ET_DIR" \
  +set fs_homepath "$HOME_TMP/sv" \
  +set fs_game "$MOD" \
  +set net_ip 127.0.0.1 \
  +set net_port "$PORT" \
  +exec ref_server.cfg \
  +map "$MAP" \
  >"$HOME_TMP/etlded.log" 2>&1 &
SERVER_PID=$!
sleep 3

cat >"$HOME_TMP/cl/$MOD/ref_ingame.cfg" <<EOF
connect 127.0.0.1:$PORT
wait 30
screenshot 11_loading_screen
wait 200
screenshot 12_spectator_hud
wait 30
openlimbomenu
wait 60
screenshot 13_limbo_menu
wait 20
openlimbomenu
wait 20
team b 1 8
wait 150
screenshot 14_ingame_hud_alive
wait 20
+scores
wait 40
screenshot 15_tab_scoreboard
-scores
wait 20
EOF

echo "==> Phase 2: capturing $MOD in-game UI on $MAP"
"$ETL" \
  +set fs_basepath "$ET_DIR" \
  +set fs_homepath "$HOME_TMP/cl" \
  +set fs_game "$MOD" \
  +set com_introplayed 1 \
  +set in_nograb 1 \
  +set r_fullscreen 0 \
  +set r_mode -1 \
  +set r_customwidth "$WIDTH" \
  +set r_customheight "$HEIGHT" \
  +set s_volume 0 \
  +wait 40 \
  +exec ref_ingame.cfg \
  >"$HOME_TMP/etl_ingame.log" 2>&1 &
CLIENT_PID=$!

sleep 14
if command -v xdotool >/dev/null 2>&1 && command -v import >/dev/null 2>&1; then
  if WID="$(wait_window "$CLIENT_PID")"; then
    xdotool windowactivate --sync "$WID" 2>/dev/null || true
    sleep 0.3
    xdotool key --window "$WID" Escape
    sleep 0.6
    import -window "$WID" "$OUT_DIR/16_ingame_pause_menu.png"
    xdotool key --window "$WID" v
    sleep 0.6
    import -window "$WID" "$OUT_DIR/17_ingame_vote_menu.png"
  fi
fi

stop_pid "$CLIENT_PID"
CLIENT_PID=""
stop_pid "$SERVER_PID"
SERVER_PID=""

while IFS= read -r -d '' shot; do
  base="$(basename "$shot")"
  cp "$shot" "$OUT_DIR/$base"
done < <(find "$HOME_TMP/cl/$MOD/screenshots" -type f \( -name '*.tga' -o -name '*.jpg' -o -name '*.png' \) -print0 2>/dev/null)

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
    tga.unlink()
PY
fi

count="$(find "$OUT_DIR" -maxdepth 1 -type f \( -name '*.png' -o -name '*.tga' -o -name '*.jpg' \) | wc -l)"
echo "==> Captured $count reference UI screenshot(s) into $OUT_DIR"
ls -la "$OUT_DIR"
