#!/usr/bin/env bash
# Visual Lab per-feature on/off screenshot sign-off (#187-#202).
#
# For every Visual Lab feature, captures an "on" screenshot (Enhanced preset, r_expEnabled 1 +
# only that feature) against a shared "off" baseline (Enhanced, r_expEnabled 0) at identical
# deterministic viewpoints (--cam-pos / --cam-look; screenshot runs hold the launch view), then
# builds per-feature contact sheets + a metrics report with
# `cargo run -p etgold-client --example ab_diff -- diff` (rows: on | off | 4x diff heatmap).
# Also captures the Options -> Visual Lab screen (every feature on, oasis loaded) at 1280x720
# and 1920x1080 via `--screenshot-screen options --options-tab visual_lab`.
#
# Viewpoints: ab_diff `viewpoints` (intermission + spawn) for oasis / goldrush / radar, plus
# battery shoreline water / underwater and radar foliage views from ab_diff `surface-view`
# (radar has map rain, so every radar view also exercises the weather features).
# `r_expPbrSidecars` uses procedural CC0 `*_n.png` sidecars generated into the temp homepath
# (ab_diff `pbr-sidecar-fixture`); no game asset is copied or modified.
#
# Still views can't show motion / gameplay-driven features: flame flicker, soft particles
# (#200 needs a smoke / explosion in view; plume particles are randomised and animated, so even
# a fixed-point spawn would not give pixel-comparable pairs), combat debris and directional
# lightgrid on player / weapon models. Their rows only measure noise; sign them off in-game.
#
# MANUAL / GPU-REQUIRED: needs a display and a Vulkan / OpenGL GPU; not for CI. Every run uses
# isolated temporary fs_homepaths (never ~/.etgold).
#
# Usage: scripts/visual_ab/capture_visual_lab.sh [OUT_DIR]
# Env:   ETGOLD_ET_DIR (default ~/etlegacy), ETGOLD_AB_CARGO_PROFILE (default --release),
#        ETGOLD_VL_FEATURES (space-separated feature keys, default all), ETGOLD_VL_MAPS
#        (default "oasis goldrush radar"), ETGOLD_VL_PER_MAP (default 1 view per map),
#        ETGOLD_VL_WATER_MAP (default battery, "" to skip water views), ETGOLD_VL_SKIP_UI=1,
#        ETGOLD_AB_WIDTH/HEIGHT (default 1280x720),
#        ETGOLD_VL_TIMEOUT (seconds per capture, default 180), ETGOLD_KEEP_HOMEPATH=1.
#
# Output: $OUT/shots/<view>/{off,<feature>}.png, $OUT/manifest.tsv, $OUT/report/report.tsv,
#         $OUT/report/<feature>/contact_sheet.png, $OUT/report/contact_sheet.png (all rows),
#         $OUT/ui/options_visual_lab_<W>x<H>.png, $OUT/ui/contact_sheet.png, $OUT/summary.tsv.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
OUT="${1:-$ROOT_DIR/target/visual-lab}"
WIDTH="${ETGOLD_AB_WIDTH:-1280}"
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
FOV="${ETGOLD_AB_FOV:-90}"
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"
MAPS="${ETGOLD_VL_MAPS:-oasis goldrush radar}"
PER_MAP="${ETGOLD_VL_PER_MAP:-1}"
# Shoreline view for the water features (battery's ocean; oasis' pools are mostly buried).
WATER_MAP="${ETGOLD_VL_WATER_MAP:-battery}"
WATER_MATCH="${ETGOLD_VL_WATER_MATCH:-ocean,water}"
TIMEOUT="${ETGOLD_VL_TIMEOUT:-180}"
# Visible-change threshold: MAE (mean absolute RGB error, 0-255) above the view's noise floor.
CHANGE_MAE="${ETGOLD_VL_CHANGE_MAE:-0.5}"

# feature key | cvars turned on (r_expEnabled 1 is always added) | view filter (all|water|...)
# `noise` re-captures the baseline (Visual Lab off) to measure run-to-run noise per view
# (animated sky / water / particles, FPS text), which the summary subtracts.
FEATURE_TABLE="$(cat <<'EOF'
noise|NONE|all,water,underwater,foliage
ibl|r_expIbl 1|all,water
dirlightgrid|r_expDirLightgrid 1|all
volumetric|r_expVolumetricFog 1|all
flicker|r_expLightFlicker 1|all
dynshadows|r_expDynamicShadows 1|all
microdetail|r_expMicroDetail 1|all
msnormals|r_expMultiScaleNormals 1|all
pom|r_expPom 1 r_expMultiScaleNormals 1|all
weather|r_expWeatherSurfaces 1|radar
foliage|r_expFoliage 1|foliage,radar
waterdepth|r_expWaterDepth 1|water
underwater|r_expUnderwaterFx 1|underwater
ssr|r_expSsr 1|all,water
smaa|r_expAaMode smaa|all
taa|r_expAaMode taa|all
cas|r_expSharpen 0.80|all
patches|r_expPatchSubdivisions 2|all
softparticles|r_expSoftParticles 1|all
debris|r_expCombatDebris 1|all
skyatmo|r_expSkyAtmosphere 1|all
sidecars|r_expPbrSidecars 1|all
particlelight|r_expParticleLighting 1|all
waterwaves|r_expWaterTessellation 2 r_expWaterWaves 1|water
alphashadows|r_expAlphaShadows 1|foliage,radar,all
localvolumetrics|r_expVolumetricLocalLights 1|all
mipbias|r_expMipBias -0.75|all,foliage
motionblur|r_expMotionBlur 0.40|all
shadowfilter|r_expShadowFilter gaussian|all
contactshadows|r_expContactShadows 1|all
tintedglass|r_expTintedGlassShadows 1|all
mood_golden|r_expMoodPreset golden_hour|all
mood_moonlit|r_expMoodPreset moonlit|all
all|ALL|all,water,underwater,foliage
EOF
)"
ALL_ON="r_expIbl 1 r_expDirLightgrid 1 r_expVolumetricFog 1 r_expLightFlicker 1 \
r_expDynamicShadows 1 r_expMicroDetail 1 r_expMultiScaleNormals 1 r_expPom 1 \
r_expWeatherSurfaces 1 r_expFoliage 1 r_expWaterDepth 1 r_expUnderwaterFx 1 r_expSsr 1 \
r_expAaMode smaa r_expSharpen 0.50 r_expPatchSubdivisions 2 r_expSoftParticles 1 \
r_expCombatDebris 1 r_expSkyAtmosphere 1 r_expPbrSidecars 1 r_expParticleLighting 1 \
r_expWaterTessellation 2 r_expWaterWaves 1 r_expAlphaShadows 1 r_expVolumetricLocalLights 1 \
r_expMipBias -0.50 r_expMotionBlur 0.30 r_expShadowFilter gaussian r_expContactShadows 1 \
r_expTintedGlassShadows 1 r_expMoodPreset golden_hour"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain (set ETGOLD_ET_DIR)"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: ETGold renders on a GPU"

mkdir -p "$OUT/shots" "$OUT/logs" "$OUT/report" "$OUT/ui"
cd "$ROOT_DIR"

cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client --example ab_diff
PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF="$BIN_DIR/examples/ab_diff"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF" ]] || die "ab_diff binary not found at $AB_DIFF"

# Isolated homepath template; every capture gets a fresh copy so no etconfig.cfg written by a
# previous run (archived r_exp* values) can leak into the next one.
TEMPLATE_HOME="$(mktemp -d -t etgold-vl-home-XXXXXX)"
RUN_HOME=""
cleanup() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TEMPLATE_HOME" ${RUN_HOME:+"$RUN_HOME"}
  fi
}
trap cleanup EXIT
SIDECAR_MAPS="$MAPS${WATER_MAP:+ $WATER_MAP}"
"$AB_DIFF" pbr-sidecar-fixture --et-dir "$ET_DIR" --maps "${SIDECAR_MAPS// /,}" --per-map 8 \
  --out "$TEMPLATE_HOME/etgold_pbr" >"$OUT/logs/sidecars.tsv"

# 1. Viewpoints.
VIEWPOINTS="$OUT/viewpoints.tsv"
"$AB_DIFF" viewpoints --et-dir "$ET_DIR" --maps "${MAPS// /,}" --per-map "$PER_MAP" >"$VIEWPOINTS"
FOLIAGE_MATCH="leaves,leaf,bush,grass,fern,ivy,hedge,plants_sd,foliage,vine"
add_view() { # add_view <map> <label> <match> [--underwater]
  "$AB_DIFF" surface-view --et-dir "$ET_DIR" --map "$1" --label "$2" --match "$3" "${@:4}" \
    >>"$VIEWPOINTS" || echo "WARN: no $2 view" >&2
}
if [[ -n "$WATER_MAP" ]]; then
  add_view "$WATER_MAP" "${WATER_MAP}_water" "$WATER_MATCH"
  add_view "$WATER_MAP" "${WATER_MAP}_underwater" "$WATER_MATCH" --underwater
fi
if [[ " $MAPS " == *" radar "* ]]; then
  add_view radar radar_foliage "$FOLIAGE_MATCH"
fi
[[ -s "$VIEWPOINTS" ]] || die "no viewpoints in $VIEWPOINTS"

view_matches() { # view_matches <label> <map> <filter[,filter...]>
  local label="$1" map="$2" f
  IFS=',' read -r -a filters <<<"$3"
  for f in "${filters[@]}"; do
    case "$f" in
      all) [[ "$label" != *_water && "$label" != *_underwater && "$label" != *_foliage ]] && return 0 ;;
      water) [[ "$label" == *_water ]] && return 0 ;;
      underwater) [[ "$label" == *_underwater ]] && return 0 ;;
      foliage) [[ "$label" == *_foliage ]] && return 0 ;;
      radar) [[ "$map" == radar ]] && return 0 ;;
      *) [[ "$label" == "$f" ]] && return 0 ;;
    esac
  done
  return 1
}

FAILURES=0
capture() { # capture <png> <map> <pos> <look> <cvars...>
  local png="$1" map="$2" pos="$3" look="$4"
  shift 4
  local sets=()
  while (($# >= 2)); do
    sets+=(+set "$1" "$2")
    shift 2
  done
  rm -rf "$RUN_HOME"
  RUN_HOME="$(mktemp -d -t etgold-vl-run-XXXXXX)"
  cp -a "$TEMPLATE_HOME/." "$RUN_HOME/"
  local log="$OUT/logs/$(basename "$(dirname "$png")")_$(basename "$png" .png).log"
  if ! timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" --et-dir "$ET_DIR" \
      --map "$map" --preset enhanced --width "$WIDTH" --height "$HEIGHT" \
      --screenshot "$png" --cam-pos "$pos" --cam-look "$look" \
      +set fs_homepath "$RUN_HOME" +set s_volume 0 \
      +set cg_draw2D 0 +set cg_drawGun 0 +set cg_drawCrosshair 0 +set cg_fov "$FOV" \
      +set con_notifytime 0 +set con_numNotifies 0 \
      "${sets[@]}" >"$log" 2>&1 || [[ ! -s "$png" ]]; then
    [[ -s "$png" ]] || { echo "FAIL: capture $png (see $log)" >&2; FAILURES=$((FAILURES + 1)); return 1; }
  fi
  if ! "$AB_DIFF" assert-not-blank "$png" --max-clear-frac 0.90 >>"$log" 2>&1; then
    echo "WARN: $png looks blank (see $log)" >&2
    FAILURES=$((FAILURES + 1))
  fi
}

# 2. Captures: one shared baseline per view, then one "on" capture per applicable feature.
: >"$OUT/manifest.tsv"
FEATURE_FILTER=" ${ETGOLD_VL_FEATURES:-} "
while IFS=$'\t' read -r label map pos look _pitch _yaw; do
  [[ -z "$label" || "$label" == \#* ]] && continue
  mkdir -p "$OUT/shots/$label"
  echo "==> $label: off (r_expEnabled 0)"
  capture "$OUT/shots/$label/off.png" "$map" "$pos" "$look" r_expEnabled 0 || continue
  while IFS='|' read -r key cvars filter; do
    [[ -z "$key" ]] && continue
    [[ "$FEATURE_FILTER" != "  " && "$FEATURE_FILTER" != *" $key "* ]] && continue
    view_matches "$label" "$map" "$filter" || continue
    [[ "$cvars" == ALL ]] && cvars="$ALL_ON"
    master=1
    [[ "$cvars" == NONE ]] && { cvars=""; master=0; }
    echo "==> $label: $key (r_expEnabled $master $cvars)"
    # shellcheck disable=SC2086 # word-split the cvar/value pairs on purpose
    if capture "$OUT/shots/$label/$key.png" "$map" "$pos" "$look" r_expEnabled "$master" $cvars; then
      printf '%s@%s\t%s\t%s\n' "$key" "$label" "$OUT/shots/$label/$key.png" \
        "$OUT/shots/$label/off.png" >>"$OUT/manifest.tsv"
    fi
  done <<<"$FEATURE_TABLE"
done <"$VIEWPOINTS"

# 3. Reports: all rows + one contact sheet per feature (rows: on | off | diff heatmap).
"$AB_DIFF" diff "$OUT/manifest.tsv" --out "$OUT/report" --thumb 426 --label-rows \
  >"$OUT/report/diff.log" || true
while IFS='|' read -r key _cvars _filter; do
  [[ -z "$key" ]] && continue
  grep -P "^\Q$key\E@" "$OUT/manifest.tsv" >"$OUT/report/$key.tsv" || { rm -f "$OUT/report/$key.tsv"; continue; }
  "$AB_DIFF" diff "$OUT/report/$key.tsv" --out "$OUT/report/$key" --thumb 426 --label-rows \
    >/dev/null || true
done <<<"$FEATURE_TABLE"

# Summary: per feature, max MAE across its views, max MAE above the view's noise floor (the
# `noise` re-capture of the baseline) and whether that excess counts as a visible change.
awk -F'\t' -v thr="$CHANGE_MAE" '
  NR > 1 && $3 != "" { split($2, a, "@"); f[NR] = a[1]; v[NR] = a[2]; m[NR] = $3;
                       if (a[1] == "noise") noise[a[2]] = $3 }
  END {
    print "feature\tviews\tmax_mae\tmax_over_noise\tvisible_change";
    for (i in f) {
      k = f[i]; ex = m[i] - (v[i] in noise ? noise[v[i]] : 0);
      if (!(k in max) || m[i] > max[k]) max[k] = m[i];
      if (!(k in over) || ex > over[k]) over[k] = ex;
      n[k]++;
    }
    for (k in max) printf "%s\t%d\t%.2f\t%.2f\t%s\n", k, n[k], max[k], over[k],
      (k != "noise" && over[k] >= thr ? "yes" : "no");
  }' "$OUT/report/report.tsv" | sort >"$OUT/summary.tsv"

# 4. Options -> Visual Lab UI screenshots (every feature on, oasis loaded).
if [[ -z "${ETGOLD_VL_SKIP_UI:-}" ]]; then
  UI_TILES=()
  for res in 1280x720 1920x1080; do
    w="${res%x*}"; h="${res#*x}"
    png="$OUT/ui/options_visual_lab_${res}.png"
    rm -rf "$RUN_HOME"; RUN_HOME="$(mktemp -d -t etgold-vl-run-XXXXXX)"
    cp -a "$TEMPLATE_HOME/." "$RUN_HOME/"
    sets=(+set r_expEnabled 1)
    # shellcheck disable=SC2086
    set -- $ALL_ON
    while (($# >= 2)); do sets+=(+set "$1" "$2"); shift 2; done
    echo "==> UI options/visual_lab $res"
    timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" --et-dir "$ET_DIR" \
      --map oasis --preset enhanced --width "$w" --height "$h" \
      --screenshot "$png" --screenshot-screen options --options-tab visual_lab \
      --screenshot-delay-secs 2.0 +set fs_homepath "$RUN_HOME" +set s_volume 0 \
      +set con_notifytime 0 +set con_numNotifies 0 "${sets[@]}" \
      >"$OUT/logs/ui_${res}.log" 2>&1 || true
    if [[ -s "$png" ]]; then
      UI_TILES+=("visual_lab_${res}=$png")
    else
      echo "FAIL: UI capture $png" >&2; FAILURES=$((FAILURES + 1))
    fi
  done
  if ((${#UI_TILES[@]} > 0)); then
    "$AB_DIFF" contact-sheet "$OUT/ui/contact_sheet.png" --cols 1 --thumb 1280 "${UI_TILES[@]}"
  fi
fi

echo "Summary (feature, views, max MAE, max MAE over noise, visible change >= $CHANGE_MAE):"
column -t "$OUT/summary.tsv" || cat "$OUT/summary.tsv"
echo "Contact sheets: $OUT/report/<feature>/contact_sheet.png ; UI: $OUT/ui/contact_sheet.png"
if ((FAILURES > 0)); then
  die "$FAILURES capture failure(s) (see $OUT/logs)"
fi
