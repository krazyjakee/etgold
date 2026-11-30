#!/usr/bin/env bash
# Reproducible Website Gallery Screenshot Capture Script.
#
# Captures matching 16:9 screenshots of ETGold (--preset etgold by default, or 3-column
# Classic+Ultra review via --compare-presets) and the stock ET:Legacy client (etl.x86_64)
# from the version-controlled viewpoint manifest `scripts/gallery/viewpoints.tsv`, converts
# them to web-optimized WebP assets + `gallery.json`, prints automated luma/contrast sanity
# metrics, and writes a labeled review contact sheet (`review_sheet.png`).
#
# MANUAL / GPU-REQUIRED: both clients need a display (X11/Wayland) and a Vulkan/OpenGL GPU.
# Every run uses isolated temporary fs_homepaths (never touches ~/.etgold or ~/.etlegacy).
#
# Usage:
#   scripts/gallery/capture_gallery.sh [OPTIONS]
#
# Options:
#   --out DIR                   Output directory for raw captures, web assets, and review sheet
#                               (default: target/gallery)
#   --site-dir DIR              Copy finished `*.webp` and `gallery.json` to DIR/assets/gallery/
#   --viewpoints FILE           Viewpoints manifest TSV (default: scripts/gallery/viewpoints.tsv)
#   --only ID[,ID...]           Capture only the listed viewpoint IDs (e.g. oasis,battery)
#   --preset NAME               ETGold preset: etgold | classic (default: etgold)
#   --presets LIST              Comma-separated presets to capture (e.g. classic,etgold)
#   --compare-presets           3-column review mode (ET:Legacy | ETGold Classic | ETGold Ultra)
#   --capture-mode MODE         server | offline | auto (default: auto; prefers local etlded)
#   --offline                   Shorthand for `--capture-mode offline`
#   --hd-pack PATH              Mount HD texture pack `.pk3` (or dir containing it) into temp home
#   --pbr-dir PATH              Mount cosmetic PBR sidecar dir into temp `<home>/etgold_pbr`
#   --visual-lab                Enable Visual Lab master switch (`r_expEnabled 1`)
#   --cvar KEY=VAL              Repeatable extra cvar passthrough (`+set KEY VAL`)
#   --settle-secs SECS          Minimum settle time after ready on clear maps (default: 1.5)
#   --weather-settle-secs SECS  Minimum settle time on rain/snow maps (default: 5.0)
#   --width W                   Capture width in pixels (default: 1920)
#   --height H                  Capture height in pixels (default: 1080)
#   --fov DEG                   Horizontal 4:3 FOV (`cg_fov`, default: 90)
#   --refresh-viewpoints        Re-extract `spectator` rows from stock BSPs before capturing
#   --skip-etlegacy             Skip ET:Legacy reference captures (ETGold-only)
#   --no-build                  Reuse existing etgold-client and ab_diff binaries
#   -h, --help                  Show this help text
#
# Environment overrides:
#   ETGOLD_ET_DIR                   Path to W:ET / ET:Legacy install (default: ~/etlegacy)
#   ETGOLD_ETL                      Path to etl.x86_64 binary (default: $ETGOLD_ET_DIR/etl.x86_64)
#   ETGOLD_ETLDED                   Path to etlded.x86_64 binary (default: $ETGOLD_ET_DIR/etlded.x86_64)
#   ETGOLD_GALLERY_CAPTURE_MODE     auto | server | offline (default: auto)
#   ETGOLD_GALLERY_MOD              ET:Legacy fs_game mod (default: legacy)
#   ETGOLD_GALLERY_PROFILE          Cargo build profile flag (default: --release)
#   ETGOLD_GALLERY_TIMEOUT          Per-capture timeout in seconds (default: 180)
#   ETGOLD_GALLERY_SETTLE           ET:Legacy wait frames after setviewpos (default: 150)
#   ETGOLD_GALLERY_WEATHER_SETTLE   ET:Legacy wait frames on rain/snow maps (default: 300)
#   ETGOLD_GALLERY_SETTLE_SECS      ETGold settle seconds on clear maps (default: 1.5)
#   ETGOLD_GALLERY_WEATHER_SECS     ETGold settle seconds on rain/snow maps (default: 5.0)
#   ETGOLD_GALLERY_WEATHER_MAPS     Comma-separated rain/snow maps (default: radar,railgun,fueldump)
#   ETGOLD_GALLERY_FRAMES           ETGold minimum frames after ready (default: 24)
#   ETGOLD_GALLERY_WEATHER_FRAMES   ETGold minimum frames on rain/snow maps (default: 120)
#   ETGOLD_GALLERY_QUALITY          Full-size WebP quality 1-100 (default: 86)
#   ETGOLD_GALLERY_THUMB_W          Thumbnail width in pixels (default: 640)
#   ETGOLD_KEEP_HOMEPATH            If non-empty, keep temporary fs_homepath directories
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_GALLERY_MOD:-legacy}"
CARGO_PROFILE="${ETGOLD_GALLERY_PROFILE:---release}"
TIMEOUT="${ETGOLD_GALLERY_TIMEOUT:-180}"
SETTLE_FRAMES="${ETGOLD_GALLERY_SETTLE:-150}"
WEATHER_SETTLE_FRAMES="${ETGOLD_GALLERY_WEATHER_SETTLE:-300}"
SETTLE_SECS="${ETGOLD_GALLERY_SETTLE_SECS:-1.5}"
WEATHER_SETTLE_SECS="${ETGOLD_GALLERY_WEATHER_SECS:-5.0}"
WEATHER_SETTLE_EXPLICIT=0
WEATHER_MAPS="${ETGOLD_GALLERY_WEATHER_MAPS:-radar,railgun,fueldump}"
ETGOLD_MIN_FRAMES="${ETGOLD_GALLERY_FRAMES:-24}"
ETGOLD_WEATHER_FRAMES="${ETGOLD_GALLERY_WEATHER_FRAMES:-120}"
WEBP_QUALITY="${ETGOLD_GALLERY_QUALITY:-86}"
THUMB_W="${ETGOLD_GALLERY_THUMB_W:-640}"

# Stock ET:Legacy renderer1 defaults for authentic reference captures.
ETL_GAMMA="${ETGOLD_GALLERY_ETL_GAMMA:-1.3}"
ETL_INTENSITY="${ETGOLD_GALLERY_ETL_INTENSITY:-1}"
ETL_MAP_OVERBRIGHT="${ETGOLD_GALLERY_ETL_MAP_OVERBRIGHT:-2}"
# GT_WOLF (2) never auto-opens the campaign limbo panel on first snapshot.
ETL_GAMETYPE="${ETGOLD_GALLERY_ETL_GAMETYPE:-2}"

OUT="$ROOT_DIR/target/gallery"
SITE_DIR=""
VIEWPOINTS="$ROOT_DIR/scripts/gallery/viewpoints.tsv"
ONLY=""
PRESET="etgold"
PRESETS_RAW=""
CAPTURE_MODE="${ETGOLD_GALLERY_CAPTURE_MODE:-auto}"
HD_PACK=""
PBR_DIR=""
VISUAL_LAB=0
EXTRA_CVARS=()
WIDTH="1920"
HEIGHT="1080"
FOV="90"
REFRESH_VIEWPOINTS=0
SKIP_ETLEGACY=0
NO_BUILD=0

die() { echo "ERROR: $*" >&2; exit 1; }

usage() {
  awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
}

while (($# > 0)); do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --site-dir) SITE_DIR="$2"; shift 2 ;;
    --viewpoints) VIEWPOINTS="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --preset) PRESET="$2"; shift 2 ;;
    --presets) PRESETS_RAW="$2"; shift 2 ;;
    --compare-presets) PRESETS_RAW="classic,etgold"; shift ;;
    --capture-mode) CAPTURE_MODE="$2"; shift 2 ;;
    --offline) CAPTURE_MODE="offline"; shift ;;
    --hd-pack) HD_PACK="$2"; shift 2 ;;
    --pbr-dir) PBR_DIR="$2"; shift 2 ;;
    --visual-lab) VISUAL_LAB=1; shift ;;
    --cvar)
      [[ "$2" == *=* ]] || die "--cvar expects KEY=VAL (got '$2')"
      EXTRA_CVARS+=("$2")
      shift 2
      ;;
    --settle-secs) SETTLE_SECS="$2"; shift 2 ;;
    --weather-settle-secs) WEATHER_SETTLE_SECS="$2"; WEATHER_SETTLE_EXPLICIT=1; shift 2 ;;
    --width) WIDTH="$2"; shift 2 ;;
    --height) HEIGHT="$2"; shift 2 ;;
    --fov) FOV="$2"; shift 2 ;;
    --refresh-viewpoints) REFRESH_VIEWPOINTS=1; shift ;;
    --skip-etlegacy) SKIP_ETLEGACY=1; shift ;;
    --no-build) NO_BUILD=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

[[ -f "$VIEWPOINTS" ]] || die "viewpoints file not found: $VIEWPOINTS"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain (set ETGOLD_ET_DIR)"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: GPU rendering requires DISPLAY or WAYLAND_DISPLAY"
command -v python3 >/dev/null 2>&1 || die "python3 is required"

# Resolve capture mode: server (local etlded, preferred default) vs offline (--map).
case "$CAPTURE_MODE" in
  auto)
    if [[ -x "$ETLDED" ]]; then
      CAPTURE_MODE="server"
    else
      echo "WARN: etlded not found at $ETLDED; falling back to offline capture mode" >&2
      CAPTURE_MODE="offline"
    fi
    ;;
  server)
    [[ -x "$ETLDED" ]] || die "etlded binary not found at $ETLDED (set ETGOLD_ETLDED or pass --offline)"
    ;;
  offline) ;;
  *) die "unknown --capture-mode '$CAPTURE_MODE' (expected: auto, server, offline)" ;;
esac

if (( SKIP_ETLEGACY == 0 )); then
  [[ -x "$ETL" ]] || die "ET:Legacy binary not found at $ETL (set ETGOLD_ETL or pass --skip-etlegacy)"
fi

# Resolve preset list (single preset or multi-preset comparison such as classic,etgold).
PRESETS=()
if [[ -n "$PRESETS_RAW" ]]; then
  IFS=',' read -r -a _raw_presets <<<"$PRESETS_RAW"
  for p in "${_raw_presets[@]}"; do
    p="${p//[[:space:]]/}"
    [[ -n "$p" ]] && PRESETS+=("$p")
  done
  (( ${#PRESETS[@]} > 0 )) || die "--presets list is empty"
  # Prefer the first non-classic preset as the primary website preset so `--presets classic,etgold`
  # and `--presets etgold,classic` both put Classic in the comparison column and Ultra in primary.
  PRESET="${PRESETS[${#PRESETS[@]}-1]}"
  for p in "${PRESETS[@]}"; do
    if [[ "${p,,}" != "classic" && "${p,,}" != "competitive" ]]; then
      PRESET="$p"
      break
    fi
  done
else
  PRESETS=("$PRESET")
fi

HAS_CLASSIC_COMPARE=0
if (( ${#PRESETS[@]} > 1 )); then
  for p in "${PRESETS[@]}"; do
    if [[ "${p,,}" == "classic" || "${p,,}" == "competitive" ]]; then
      HAS_CLASSIC_COMPARE=1
    fi
  done
fi

# Ensure weather settle is at least clear-map settle when caller only passed --settle-secs.
if (( WEATHER_SETTLE_EXPLICIT == 0 )); then
  WEATHER_SETTLE_SECS="$(python3 -c 'import sys; a=float(sys.argv[1]); b=float(sys.argv[2]); print(f"{max(a, b):g}")' "$SETTLE_SECS" "$WEATHER_SETTLE_SECS")"
fi

# Resolve optional HD texture pack (.pk3 file or directory containing it).
HD_PACK_ABS=""
HD_PACK_NAME=""
HD_PACK_BYTES="0"
if [[ -n "$HD_PACK" ]]; then
  if [[ -f "$HD_PACK" ]]; then
    HD_PACK_ABS="$(cd "$(dirname "$HD_PACK")" && pwd)/$(basename "$HD_PACK")"
  elif [[ -f "$HD_PACK/installed/z_etgold_hd_v1.pk3" ]]; then
    HD_PACK_ABS="$(cd "$HD_PACK/installed" && pwd)/z_etgold_hd_v1.pk3"
  elif [[ -f "$HD_PACK/z_etgold_hd_v1.pk3" ]]; then
    HD_PACK_ABS="$(cd "$HD_PACK" && pwd)/z_etgold_hd_v1.pk3"
  elif [[ -d "$HD_PACK" ]]; then
    first_pk3="$(find "$HD_PACK" -maxdepth 2 -type f -name '*.pk3' | head -n 1 || true)"
    [[ -n "$first_pk3" ]] || die "no .pk3 found inside --hd-pack directory: $HD_PACK"
    HD_PACK_ABS="$(cd "$(dirname "$first_pk3")" && pwd)/$(basename "$first_pk3")"
  else
    die "--hd-pack path not found: $HD_PACK"
  fi
  HD_PACK_NAME="$(basename "$HD_PACK_ABS")"
  HD_PACK_BYTES="$(python3 -c 'import os,sys; print(os.path.getsize(sys.argv[1]))' "$HD_PACK_ABS")"
  (( HD_PACK_BYTES > 0 )) || die "HD pack file is empty: $HD_PACK_ABS"
fi

# Resolve optional local PBR sidecar directory (<homepath>/etgold_pbr).
PBR_DIR_ABS=""
PBR_FILE_COUNT="0"
if [[ -n "$PBR_DIR" ]]; then
  [[ -d "$PBR_DIR" ]] || die "--pbr-dir directory not found: $PBR_DIR"
  PBR_DIR_ABS="$(cd "$PBR_DIR" && pwd)"
  PBR_FILE_COUNT="$(find "$PBR_DIR_ABS" -type f \( -name '*_n.*' -o -name '*_r.*' -o -name '*_m.*' -o -name '*_h.*' \) | wc -l | tr -d ' ')"
fi

# Build deduplicated cvar list (Visual Lab / PBR defaults first, user --cvar overrides last).
cvar_is_set() {
  local target="${1,,}"
  if (( ${#EXTRA_CVARS[@]} == 0 )); then
    return 1
  fi
  for kv in "${EXTRA_CVARS[@]}"; do
    local k="${kv%%=*}"
    if [[ "${k,,}" == "$target" ]]; then
      return 0
    fi
  done
  return 1
}

EFFECTIVE_CVARS=()
if (( VISUAL_LAB == 1 )) || [[ -n "$PBR_DIR_ABS" ]]; then
  if ! cvar_is_set "r_expEnabled"; then
    EFFECTIVE_CVARS+=("r_expEnabled=1")
  fi
fi
if [[ -n "$PBR_DIR_ABS" ]]; then
  if ! cvar_is_set "r_expPbrSidecars"; then
    EFFECTIVE_CVARS+=("r_expPbrSidecars=1")
  fi
fi
if (( ${#EXTRA_CVARS[@]} > 0 )); then
  EFFECTIVE_CVARS+=("${EXTRA_CVARS[@]}")
fi

is_weather_map() {
  local target="${1,,}"
  local IFS=','
  local m
  for m in $WEATHER_MAPS; do
    m="${m//[[:space:]]/}"
    if [[ "${m,,}" == "$target" ]]; then
      return 0
    fi
  done
  return 1
}

preset_uses_hd_pack() {
  local p="${1,,}"
  [[ -n "$HD_PACK_ABS" ]] || return 1
  # In 3-column Classic+Ultra comparison mode keep Classic on stock textures for true parity.
  if (( HAS_CLASSIC_COMPARE == 1 )) && [[ "$p" == "classic" || "$p" == "competitive" ]]; then
    return 1
  fi
  return 0
}

mkdir -p "$OUT/raw/etgold" "$OUT/raw/etlegacy" "$OUT/logs" "$OUT/web"
if (( HAS_CLASSIC_COMPARE == 1 )); then
  mkdir -p "$OUT/raw/etgold_classic"
fi
cd "$ROOT_DIR"

PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
TARGET_DIR="${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' 2>/dev/null || echo "$ROOT_DIR/target")}"
BIN_DIR="$TARGET_DIR/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF_BIN="$BIN_DIR/examples/ab_diff"

if (( NO_BUILD == 0 )); then
  echo "==> Building etgold-client and ab_diff ($PROFILE_DIR)"
  cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client --example ab_diff
fi
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF_BIN" ]] || die "ab_diff binary not found at $AB_DIFF_BIN"

BUILDER="$ROOT_DIR/scripts/gallery/build_gallery_assets.py"

# Optionally refresh `spectator` rows in viewpoints.tsv directly from the stock BSPs.
if (( REFRESH_VIEWPOINTS == 1 )); then
  echo "==> Extracting neutral spectator viewpoints from stock BSPs"
  SPECTATOR_MAPS="$(awk -F'\t' '!/^[[:space:]]*#/ && NF >= 9 && $5 == "spectator" { print $2 }' "$VIEWPOINTS" | awk '!seen[$0]++' | paste -sd, -)"
  if [[ -n "$SPECTATOR_MAPS" ]]; then
    EXTRACTED="$OUT/extracted_spectator.tsv"
    "$AB_DIFF_BIN" viewpoints --et-dir "$ET_DIR" --maps "$SPECTATOR_MAPS" --per-map 1 --neutral-spectator >"$EXTRACTED"
    python3 "$BUILDER" --viewpoints "$VIEWPOINTS" --refresh-from "$EXTRACTED"
  fi
fi

# Resolve selected viewpoints (deriving cam_look from pitch/yaw when `-`).
RESOLVED="$OUT/resolved_viewpoints.tsv"
python3 "$BUILDER" --viewpoints "$VIEWPOINTS" --only "$ONLY" --emit-resolved >"$RESOLVED"
[[ -s "$RESOLVED" ]] || die "no viewpoints matched"

# Isolated temporary homepaths so neither ~/.etgold nor ~/.etlegacy is ever touched.
TMP_ROOT="$(mktemp -d -t etgold-gallery-XXXXXX)"
ACTIVE_SERVER_PID=""

stop_active_server() {
  if [[ -n "$ACTIVE_SERVER_PID" ]] && kill -0 "$ACTIVE_SERVER_PID" 2>/dev/null; then
    kill "$ACTIVE_SERVER_PID" 2>/dev/null || true
    wait "$ACTIVE_SERVER_PID" 2>/dev/null || true
  fi
  ACTIVE_SERVER_PID=""
}

cleanup() {
  stop_active_server
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TMP_ROOT"
  fi
}
trap cleanup EXIT

pick_ephemeral_port() {
  python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()' 2>/dev/null \
    || echo $(( 28000 + (RANDOM % 2000) ))
}

start_map_server() {
  local map="$1"
  local port="$2"
  local server_home="$TMP_ROOT/etlded_${map}"
  local server_log="$OUT/logs/etlded_${map}.log"
  mkdir -p "$server_home"

  ETGOLD_ET_DIR="$ET_DIR" \
  ETGOLD_ETLDED="$ETLDED" \
  ETGOLD_MOD="$MOD" \
  ETGOLD_MAP="$map" \
  ETGOLD_MAP_CMD="devmap" \
  ETGOLD_PORT="$port" \
  ETGOLD_HOMEPATH="$server_home" \
  ETGOLD_SV_PURE="0" \
  ETGOLD_GAMETYPE="$ETL_GAMETYPE" \
  ETGOLD_EXTRA_ARGS="+set g_doWarmup 0 +set g_warmup 0 +set timelimit 30" \
    "$ROOT_DIR/scripts/etlded/run_test_server.sh" >"$server_log" 2>&1 &
  ACTIVE_SERVER_PID=$!

  local ready=0
  for _ in $(seq 1 60); do
    if ! kill -0 "$ACTIVE_SERVER_PID" 2>/dev/null; then
      echo "FAIL: etlded exited prematurely for $map (see $server_log)" >&2
      ACTIVE_SERVER_PID=""
      return 1
    fi
    if grep -qE "InitGame|Game Initialization|Opening IP socket|Hitch warning" "$server_log" 2>/dev/null; then
      ready=1
      break
    fi
    sleep 0.5
  done
  if (( ready == 0 )); then
    echo "FAIL: timed out waiting for etlded on $map (see $server_log)" >&2
    stop_active_server
    return 1
  fi
  # Give qagame + map scripts a moment to finish initial entity spawns (radar dishes, vehicles, etc.).
  sleep 1
  return 0
}

stage_homepath() {
  local run_home="$1"
  local preset="$2"
  mkdir -p "$run_home/$MOD"
  if preset_uses_hd_pack "$preset"; then
    mkdir -p "$run_home/etgold-packs/etgold-hd/installed"
    ln -s "$HD_PACK_ABS" "$run_home/etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3" 2>/dev/null \
      || cp "$HD_PACK_ABS" "$run_home/etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3"
    : >"$run_home/etgold-packs/etgold-hd/enabled"
  fi
  if [[ -n "$PBR_DIR_ABS" ]]; then
    ln -s "$PBR_DIR_ABS" "$run_home/etgold_pbr" 2>/dev/null \
      || cp -R "$PBR_DIR_ABS" "$run_home/etgold_pbr"
  fi
}

# Print explicit capture configuration summary so logs are never opaque (#8).
echo "==> Gallery Capture Configuration"
echo "  capture_mode : $CAPTURE_MODE (mod=$MOD, gametype=$ETL_GAMETYPE)"
echo "  presets      : ${PRESETS[*]} (primary=$PRESET)"
echo "  resolution   : ${WIDTH}x${HEIGHT} (fov=$FOV)"
echo "  settle       : clear=${SETTLE_SECS}s (${ETGOLD_MIN_FRAMES}f), weather=${WEATHER_SETTLE_SECS}s (${ETGOLD_WEATHER_FRAMES}f) [${WEATHER_MAPS}]"
if [[ -n "$HD_PACK_ABS" ]]; then
  echo "  hd_pack      : $HD_PACK_ABS ($HD_PACK_BYTES bytes)"
else
  echo "  hd_pack      : OFF"
fi
if [[ -n "$PBR_DIR_ABS" ]]; then
  echo "  pbr_sidecars : $PBR_DIR_ABS ($PBR_FILE_COUNT sidecar files)"
else
  echo "  pbr_sidecars : OFF"
fi
if (( ${#EFFECTIVE_CVARS[@]} > 0 )); then
  echo "  extra_cvars  : ${EFFECTIVE_CVARS[*]}"
else
  echo "  extra_cvars  : none"
fi

FAILURES=0
HD_MOUNTED_STATUS="None"

# 1. Capture ETGold screenshots (grouped by map so ephemeral etlded boots once per map).
for map in $(awk -F'\t' '{ print $2 }' "$RESOLVED" | awk '!seen[$0]++'); do
  SERVER_PORT=""
  if [[ "$CAPTURE_MODE" == "server" ]]; then
    SERVER_PORT="$(pick_ephemeral_port)"
    echo "==> Booting ephemeral etlded for map=$map on 127.0.0.1:$SERVER_PORT"
    if ! start_map_server "$map" "$SERVER_PORT"; then
      FAILURES=$((FAILURES + 1))
      continue
    fi
  fi

  while IFS=$'\t' read -r shot_id row_map pos look pitch yaw; do
    [[ "$row_map" == "$map" ]] || continue

    if is_weather_map "$map"; then
      shot_settle="$WEATHER_SETTLE_SECS"
      shot_frames="$ETGOLD_WEATHER_FRAMES"
    else
      shot_settle="$SETTLE_SECS"
      shot_frames="$ETGOLD_MIN_FRAMES"
    fi

    for p in "${PRESETS[@]}"; do
      p_key="${p,,}"
      run_home="$TMP_ROOT/etgold_${p_key}_${shot_id}"
      stage_homepath "$run_home" "$p"

      if (( HAS_CLASSIC_COMPARE == 1 )) && [[ "$p_key" == "classic" || "$p_key" == "competitive" ]]; then
        png="$OUT/raw/etgold_classic/${shot_id}.png"
        log="$OUT/logs/etgold_classic_${shot_id}.log"
      else
        png="$OUT/raw/etgold/${shot_id}.png"
        log="$OUT/logs/etgold_${p_key}_${shot_id}.log"
      fi
      rm -f "$png"

      CLIENT_ARGS=(
        --et-dir "$ET_DIR"
        --preset "$p"
        --width "$WIDTH"
        --height "$HEIGHT"
        --screenshot "$png"
        --screenshot-frames "$shot_frames"
        --screenshot-delay-secs "$shot_settle"
        --cam-pos "$pos"
        --cam-look "$look"
        +set fs_homepath "$run_home"
        +set fs_game "$MOD"
        +set cl_profile gallery
        +set cl_allowDownload 0
        +set s_volume 0
        +set cg_draw2D 0
        +set cg_drawGun 0
        +set cg_drawCrosshair 0
        +set cg_drawFPS 0
        +set cg_specHelp 0
        +set cg_fov "$FOV"
        +set con_notifytime 0
        +set con_numNotifies 0
      )

      if [[ "$CAPTURE_MODE" == "server" ]]; then
        # Move the server-side spectator PVS origin to the target pose (especially for custom views).
        pos_spaces="${pos//,/ }"
        cat >"$run_home/$MOD/gallery_view.cfg" <<EOF
wait 45
setviewpos $pos_spaces $pitch $yaw 0 1
EOF
        CLIENT_ARGS+=(--connect "127.0.0.1:$SERVER_PORT" +exec gallery_view.cfg)
      else
        CLIENT_ARGS+=(--map "$map")
      fi

      if (( ${#EFFECTIVE_CVARS[@]} > 0 )); then
        for kv in "${EFFECTIVE_CVARS[@]}"; do
          k="${kv%%=*}"
          v="${kv#*=}"
          CLIENT_ARGS+=(+set "$k" "$v")
        done
      fi

      echo "  -> etgold [$shot_id] preset=$p mode=$CAPTURE_MODE map=$map settle=${shot_settle}s/${shot_frames}f"
      if preset_uses_hd_pack "$p"; then
        CAPTURE_CMD=(env "ETGOLD_HD_PACK_BYTES=$HD_PACK_BYTES" timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" "${CLIENT_ARGS[@]}")
      else
        CAPTURE_CMD=(timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" "${CLIENT_ARGS[@]}")
      fi

      if ! "${CAPTURE_CMD[@]}" >"$log" 2>&1 || [[ ! -s "$png" ]]; then
        echo "FAIL: ETGold capture failed for $shot_id ($p) (see $log)" >&2
        FAILURES=$((FAILURES + 1))
        continue
      fi

      if [[ "$CAPTURE_MODE" == "server" ]] && ! grep -q "gamestate received" "$log"; then
        echo "FAIL: ETGold ($shot_id, $p) never received server gamestate from etlded (see $log)" >&2
        FAILURES=$((FAILURES + 1))
        continue
      fi

      if preset_uses_hd_pack "$p"; then
        # Strip ANSI color escapes emitted by tracing before matching hd_textures status.
        log_plain="$(sed -r 's/\x1b\[[0-9;]*m//g' "$log")"
        if grep -q "hd_textures=Some(Active)" <<<"$log_plain"; then
          HD_MOUNTED_STATUS="Active"
        elif grep -q "hd_textures=Some(BlockedByPureServer)" <<<"$log_plain"; then
          HD_MOUNTED_STATUS="BlockedByPureServer"
          echo "WARN: HD pack blocked by sv_pure for $shot_id ($p) (see $log)" >&2
        elif grep -q "hd_textures=Some(NotMounted)" <<<"$log_plain"; then
          HD_MOUNTED_STATUS="NotMounted"
          echo "WARN: HD pack not mounted for $shot_id ($p) (see $log)" >&2
        else
          HD_MOUNTED_STATUS="NotDetected"
          echo "WARN: HD pack was not reported Active in $log" >&2
        fi
      fi

      if ! "$AB_DIFF_BIN" assert-not-blank "$png" --max-clear-frac 0.90 >>"$log" 2>&1; then
        echo "FAIL: ETGold screenshot looks blank for $shot_id ($p) (see $log)" >&2
        FAILURES=$((FAILURES + 1))
      fi
    done
  done <"$RESOLVED"

  stop_active_server
done

# 2. Capture stock ET:Legacy screenshots at identical camera pose and FOV.
if (( SKIP_ETLEGACY == 0 )); then
  echo "==> Capturing ET:Legacy (${WIDTH}x${HEIGHT}, fov=${FOV})"
  etl_home="$TMP_ROOT/etlegacy"
  mkdir -p "$etl_home/$MOD"

  for map in $(awk -F'\t' '{ print $2 }' "$RESOLVED" | awk '!seen[$0]++'); do
    if is_weather_map "$map"; then
      etl_settle="$WEATHER_SETTLE_FRAMES"
    else
      etl_settle="$SETTLE_FRAMES"
    fi

    cfg="$etl_home/$MOD/etgold_gallery_${map}.cfg"
    {
      echo "set r_fullscreen 0; set r_noborder 1; set r_mode -1; set r_customwidth $WIDTH; set r_customheight $HEIGHT"
      echo "set cg_fov $FOV; set cg_draw2D 0; set cg_drawGun 0; set cg_drawCrosshair 0; set cg_crosshairSize 0; set cg_crosshairAlpha 0; set cg_crosshairAlphaAlt 0; set cg_drawCrosshairNames 0; set cg_drawFPS 0; set cg_lagometer 0"
      echo "set con_notifytime 0; set con_numNotifies 0; set com_maxfps 60; set s_volume 0; set r_gamma $ETL_GAMMA"
      awk -F'\t' -v map="$map" -v settle="$etl_settle" '
        $2 == map {
          split($3, p, ",");
          printf "setviewpos %s %s %s %s %s 0 1\n", p[1], p[2], p[3], $5, $6;
          printf "wait %d\n", settle;
          printf "screenshotJPEG gallery_%s\n", $1;
          printf "wait 30\n";
        }' "$RESOLVED"
      echo "quit"
    } >"$cfg"

    echo "  -> etl.x86_64 map=$map settle=${etl_settle}f"
    log="$OUT/logs/etlegacy_${map}.log"
    timeout --signal=TERM --kill-after=10 300 \
      "$ETL" \
        +set fs_basepath "$ET_DIR" \
        +set fs_homepath "$etl_home" \
        +set fs_game "$MOD" \
        +set sv_pure 0 \
        +set g_gametype "$ETL_GAMETYPE" \
        +set r_fullscreen 0 \
        +set r_noborder 1 \
        +set r_mode -1 \
        +set r_customwidth "$WIDTH" \
        +set r_customheight "$HEIGHT" \
        +set r_intensity "$ETL_INTENSITY" \
        +set r_mapOverBrightBits "$ETL_MAP_OVERBRIGHT" \
        +set r_overBrightBits 0 \
        +devmap "$map" \
        +wait 400 \
        +exec "etgold_gallery_${map}.cfg" \
        >"$log" 2>&1 || echo "WARN: etl.x86_64 exited non-zero for $map (see $log)" >&2
  done

  while IFS= read -r -d '' shot; do
    base="$(basename "$shot" .jpg)"
    id="${base#gallery_}"
    cp "$shot" "$OUT/raw/etlegacy/${id}.jpg"
  done < <(find "$etl_home" -type f -name 'gallery_*.jpg' -print0)
fi

# 3. Write machine-readable capture configuration metadata (#8).
CAPTURE_CONFIG_JSON="$OUT/capture_config.json"
python3 - "$CAPTURE_CONFIG_JSON" \
  "$CAPTURE_MODE" "$PRESET" "$(IFS=','; echo "${PRESETS[*]}")" \
  "$HD_PACK_ABS" "$HD_PACK_NAME" "$HD_PACK_BYTES" "$HD_MOUNTED_STATUS" \
  "$PBR_DIR_ABS" "$PBR_FILE_COUNT" \
  "$SETTLE_SECS" "$WEATHER_SETTLE_SECS" "$WEATHER_MAPS" \
  "$FOV" "$WIDTH" "$HEIGHT" "$MOD" \
  ${EFFECTIVE_CVARS[@]+"${EFFECTIVE_CVARS[@]}"} <<'PY'
import json, sys
from pathlib import Path

out_path = Path(sys.argv[1])
capture_mode = sys.argv[2]
primary_preset = sys.argv[3]
presets = [p for p in sys.argv[4].split(",") if p]
hd_path, hd_name, hd_bytes, hd_status = sys.argv[5], sys.argv[6], int(sys.argv[7]), sys.argv[8]
pbr_path, pbr_files = sys.argv[9], int(sys.argv[10])
settle_secs, weather_settle_secs = float(sys.argv[11]), float(sys.argv[12])
weather_maps = [m.strip() for m in sys.argv[13].split(",") if m.strip()]
fov, width, height, mod = float(sys.argv[14]), int(sys.argv[15]), int(sys.argv[16]), sys.argv[17]
cvar_args = sys.argv[18:]

extra_cvars = {}
r_exp_flags = {}
for kv in cvar_args:
    if "=" in kv:
        k, v = kv.split("=", 1)
        extra_cvars[k] = v
        if k.lower().startswith("r_exp"):
            r_exp_flags[k] = v

vl_enabled = any(
    k.lower() == "r_expenabled" and v.strip().lower() not in ("0", "false", "off", "")
    for k, v in r_exp_flags.items()
)

cfg = {
    "captureMode": capture_mode,
    "primaryPreset": primary_preset,
    "presets": presets,
    "width": width,
    "height": height,
    "fov": fov,
    "etlegacyMod": mod,
    "settleSecs": settle_secs,
    "weatherSettleSecs": weather_settle_secs,
    "weatherMaps": weather_maps,
    "hdPack": {
        "enabled": bool(hd_path),
        "path": hd_path or None,
        "name": hd_name or None,
        "bytes": hd_bytes if hd_path else 0,
        "mountedStatus": hd_status if hd_path else "None",
    },
    "pbrSidecars": {
        "enabled": bool(pbr_path),
        "path": pbr_path or None,
        "files": pbr_files if pbr_path else 0,
    },
    "visualLab": {
        "enabled": vl_enabled,
        "flags": r_exp_flags,
    },
    "extraCvars": extra_cvars,
}
out_path.write_text(json.dumps(cfg, indent=2) + "\n", encoding="utf-8")
PY

# 4. Convert to WebP (full + thumbnails), write gallery.json + metrics, and build review sheet.
echo "==> Building web-optimized gallery assets"
BUILD_ARGS=(
  --viewpoints "$VIEWPOINTS"
  --etgold-dir "$OUT/raw/etgold"
  --out-dir "$OUT/web"
  --preset "$PRESET"
  --capture-config "$CAPTURE_CONFIG_JSON"
  --full-width "$WIDTH"
  --full-height "$HEIGHT"
  --thumb-width "$THUMB_W"
  --quality "$WEBP_QUALITY"
  --review-sheet "$OUT/review_sheet.png"
)
if (( HAS_CLASSIC_COMPARE == 1 )); then
  BUILD_ARGS+=(--classic-dir "$OUT/raw/etgold_classic")
fi
if [[ -n "$ONLY" ]]; then
  BUILD_ARGS+=(--only "$ONLY")
fi
if (( SKIP_ETLEGACY == 0 )); then
  BUILD_ARGS+=(--etlegacy-dir "$OUT/raw/etlegacy")
fi
if ! python3 "$BUILDER" "${BUILD_ARGS[@]}"; then
  FAILURES=$((FAILURES + 1))
fi

# 5. Optionally sync web assets directly into a gh-pages checkout.
if [[ -n "$SITE_DIR" ]]; then
  DEST="$SITE_DIR/assets/gallery"
  echo "==> Syncing web assets into $DEST"
  mkdir -p "$DEST"
  if [[ -z "$ONLY" ]]; then
    # Clean stale gallery webp files when regenerating the full gallery.
    rm -f "$DEST"/*.webp
  fi
  cp "$OUT/web"/*.webp "$OUT/web/gallery.json" "$DEST/"
  if [[ -f "$SITE_DIR/index.html" && -f "$ROOT_DIR/scripts/gallery/stamp_site_hashes.py" ]]; then
    python3 "$ROOT_DIR/scripts/gallery/stamp_site_hashes.py" "$SITE_DIR"
  fi
fi

if (( FAILURES > 0 )); then
  die "gallery capture completed with $FAILURES failure(s) (see $OUT/logs)"
fi

echo "PASS: Gallery assets ready in $OUT/web (review sheet: $OUT/review_sheet.png)"
