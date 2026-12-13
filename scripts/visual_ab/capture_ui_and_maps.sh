#!/usr/bin/env bash
# Automated UI & Visual Regression Screenshot Suite (#132):
# Captures all player-facing UI screens at 1280x720 (16:9), 1920x1080 (16:9), and
# 2560x1080 (21:9), captures loaded Explore Map (oasis), verifies animated `et_clouds`
# between t=0 and t=2s, asserts Main Menu logo aspect ratio, asserts non-blank frames,
# and builds a labeled contact sheet using an isolated temporary `fs_homepath`.
#
# MANUAL / GPU-REQUIRED: needs a display (X11 / Wayland) and Vulkan/OpenGL GPU.
# Usage: scripts/visual_ab/capture_ui_and_maps.sh [OUT_DIR]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
OUT="${1:-$ROOT_DIR/target/visual-ui-suite}"
CARGO_PROFILE="${ETGOLD_UI_CARGO_PROFILE:---release}"
EXPLORE_MAP="${ETGOLD_UI_MAP:-oasis}"
RESOLUTIONS="${ETGOLD_UI_RESOLUTIONS:-1280x720 1920x1080 2560x1080}"
SCREENS="${ETGOLD_UI_SCREENS:-wizard main browser options explore limbo hud scoreboard esc debrief}"
MAX_CLEAR_FRAC="${ETGOLD_UI_MAX_CLEAR_FRAC:-0.80}"
MIN_ANIM_MAE="${ETGOLD_UI_MIN_ANIM_MAE:-0.5}"
LOGO_TOLERANCE="${ETGOLD_UI_LOGO_TOLERANCE:-0.05}"
RUN_CLASSIC_AB="${ETGOLD_RUN_CLASSIC_AB:-0}"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain (set ETGOLD_ET_DIR)"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: ETGold requires a GPU display"

TMP_HOME="$(mktemp -d -t etgold-ui-suite-XXXXXX)"
cleanup() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TMP_HOME"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT/screens" "$OUT/logs"
cd "$ROOT_DIR"

cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client
cargo build -q $CARGO_PROFILE -p etgold-client-lib --example ab_diff
PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF_BIN="$BIN_DIR/examples/ab_diff"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF_BIN" ]] || die "ab_diff binary not found at $AB_DIFF_BIN"

read -r -a RES_LIST <<<"$RESOLUTIONS"
read -r -a SCREEN_LIST <<<"$SCREENS"

TILES=()
FAILURES=0

capture_one() {
  local label="$1"
  local screen="$2"
  local w="$3"
  local h="$4"
  local extra_map="$5"
  local delay_secs="$6"
  local png="$OUT/screens/${label}.png"
  local meta="$OUT/screens/${label}.meta.json"
  local log="$OUT/logs/${label}.log"

  local args=(
    --et-dir "$ET_DIR"
    --preset etgold
    --width "$w"
    --height "$h"
    --screenshot "$png"
    --screenshot-screen "$screen"
    --screenshot-meta "$meta"
    --screenshot-delay-secs "$delay_secs"
    +set fs_homepath "$TMP_HOME"
    +set s_volume 0
  )
  if [[ -n "$extra_map" ]]; then
    args+=(--map "$extra_map")
  fi

  echo "==> capture $label (${w}x${h}, screen=${screen}, map=${extra_map:-none}, delay=${delay_secs}s)"
  if ! timeout --signal=TERM --kill-after=10 120 "$ETGOLD_BIN" "${args[@]}" >"$log" 2>&1; then
    echo "FAIL: etgold-client exited non-zero for $label (see $log)" >&2
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  if [[ ! -s "$png" ]]; then
    echo "FAIL: screenshot missing or empty for $label ($png)" >&2
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  local max_clear="$MAX_CLEAR_FRAC"
  if [[ "$screen" == "wizard" ]]; then
    # Centered first-launch modal over dark pre-VFS background has >80% uniform surround at 1080p/21:9.
    max_clear="0.92"
  fi
  if ! "$AB_DIFF_BIN" assert-not-blank "$png" --max-clear-frac "$max_clear"; then
    FAILURES=$((FAILURES + 1))
  fi
  TILES+=("${label}=${png}")
}

# 1. Capture all major UI screens across target aspect ratios (16:9 and 21:9).
for res in "${RES_LIST[@]}"; do
  w="${res%x*}"
  h="${res#*x}"
  for screen in "${SCREEN_LIST[@]}"; do
    map_arg=""
    case "$screen" in
      limbo|hud|scoreboard|esc|debrief) map_arg="$EXPLORE_MAP" ;;
    esac
    label="${screen}_${w}x${h}"
    if capture_one "$label" "$screen" "$w" "$h" "$map_arg" "0.0"; then
      if [[ "$screen" == "main" ]]; then
        if ! "$AB_DIFF_BIN" assert-logo-aspect "$OUT/screens/${label}.meta.json" \
          --tolerance "$LOGO_TOLERANCE"; then
          FAILURES=$((FAILURES + 1))
        fi
      fi
    fi
  done
done

# 2. Explore Map loaded 3D world check (must NOT be a blank ClearColor blue frame).
capture_one "explore_loaded_${EXPLORE_MAP}_1280x720" "explore" 1280 720 "$EXPLORE_MAP" "0.2" || true

# 3. Animated `et_clouds` backdrop check: t=0 vs t=2s on Main Menu must differ.
capture_one "main_anim_t0_1280x720" "main" 1280 720 "" "0.0" || true
capture_one "main_anim_t2_1280x720" "main" 1280 720 "" "2.0" || true
if [[ -s "$OUT/screens/main_anim_t0_1280x720.png" && -s "$OUT/screens/main_anim_t2_1280x720.png" ]]; then
  if ! "$AB_DIFF_BIN" assert-diff \
    "$OUT/screens/main_anim_t0_1280x720.png" \
    "$OUT/screens/main_anim_t2_1280x720.png" \
    --min-mae "$MIN_ANIM_MAE"; then
    FAILURES=$((FAILURES + 1))
  fi
fi

# 4. Build a single labeled review contact sheet across all captured screens & resolutions.
if (( ${#TILES[@]} > 0 )); then
  "$AB_DIFF_BIN" contact-sheet "$OUT/contact_sheet.png" --cols 3 --thumb 480 "${TILES[@]}"
fi

# 5. Optional classic-preset A/B comparison against etl.x86_64.
if [[ "$RUN_CLASSIC_AB" == "1" ]]; then
  if ! "$ROOT_DIR/scripts/visual_ab/capture_classic_ab.sh" "$OUT/classic-ab"; then
    FAILURES=$((FAILURES + 1))
  fi
fi

if (( FAILURES > 0 )); then
  die "UI visual regression suite completed with $FAILURES failure(s) (see $OUT)"
fi

echo "PASS: UI & visual regression suite clean. Contact sheet: $OUT/contact_sheet.png"
