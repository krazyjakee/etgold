#!/usr/bin/env bash
# Classic-preset visual A/B capture (#112): screenshots ETGold (--preset classic) and the stock
# ET:Legacy client (etl.x86_64) at identical viewpoints on stock maps, then builds a contact
# sheet + metrics report with `cargo run -p etgold-client --example ab_diff`.
#
# MANUAL / GPU-REQUIRED: both renderers need a display and an OpenGL / Vulkan capable GPU.
# Not for CI. Output: $OUT/{etgold,etl}/<label>.(png|jpg), $OUT/manifest.tsv,
# $OUT/report/report.tsv and $OUT/report/contact_sheet.png (rows: etgold | etl | diff heatmap).
#
# Usage: scripts/visual_ab/capture_classic_ab.sh [OUT_DIR] [VIEWPOINTS.tsv]
#   VIEWPOINTS.tsv: label<TAB>map<TAB>x,y,z<TAB>lx,ly,lz<TAB>pitch<TAB>yaw (eye position, ET
#   Z-up units). Default: generated from the stock BSPs (intermission camera + a team spawn
#   for oasis, goldrush, radar, fueldump, battery), saved to $OUT/viewpoints.tsv for reuse.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
MOD="${ETGOLD_AB_MOD:-legacy}"
OUT="${1:-$ROOT_DIR/target/visual-ab}"
VIEWPOINTS="${2:-}"
WIDTH="${ETGOLD_AB_WIDTH:-1280}"     # etgold's default window is 1280x720
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
FOV="${ETGOLD_AB_FOV:-90}"
SETTLE_FRAMES="${ETGOLD_AB_SETTLE_FRAMES:-150}"
MAX_MAE="${ETGOLD_AB_MAX_MAE:-}"     # optional failure threshold for ab_diff
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"
# Brightness parity: ET:Legacy renderer1 defaults (r_gamma 1.3, r_intensity 1,
# r_mapOverBrightBits 2). Forced on both clients so archived profile values (e.g. an old
# `seta r_gamma "1.0"` in ~/.etgold) cannot skew the comparison. etl.x86_64 bakes r_gamma into
# screenshotJPEG (R_GammaCorrect with hardware gamma), so its shots include it.
GAMMA="${ETGOLD_AB_GAMMA:-1.3}"
INTENSITY="${ETGOLD_AB_INTENSITY:-1}"
MAP_OVERBRIGHT="${ETGOLD_AB_MAP_OVERBRIGHT_BITS:-2}"
# Objective (non-campaign) gametype: in campaign mode (g_gametype 4) cgame auto-opens the
# limbo panel on the first snapshot of every map that belongs to a campaign
# (cg_snapshot.c: campaignInfoLoaded -> CG_LimboMenu_f), which covered the oasis / radar /
# battery reference shots. GT_WOLF never auto-opens it.
GAMETYPE="${ETGOLD_AB_GAMETYPE:-2}"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ -x "$ETL" ]] || die "etl client not found at $ETL"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: both clients render on a GPU"

mkdir -p "$OUT/etgold" "$OUT/etl" "$OUT/report"
cd "$ROOT_DIR"

if [[ -z "$VIEWPOINTS" ]]; then
  VIEWPOINTS="$OUT/viewpoints.tsv"
  cargo run -q -p etgold-client --example ab_diff -- viewpoints --et-dir "$ET_DIR" >"$VIEWPOINTS"
fi
[[ -s "$VIEWPOINTS" ]] || die "no viewpoints in $VIEWPOINTS"

cargo build -q $CARGO_PROFILE -p etgold-client
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)"
ETGOLD_BIN="$BIN_DIR/etgold-client"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"

# Isolated temporary homepaths so neither $HOME/.etgold nor $HOME/.etlegacy is ever touched.
etgold_home="$(mktemp -d -t etgold-ab-etgold-XXXXXX)"
home="$(mktemp -d -t etgold-ab-etl-XXXXXX)"
cleanup_homes() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$etgold_home" "$home"
  fi
}
trap cleanup_homes EXIT

# 1. ETGold: one process per viewpoint (it exits after writing the screenshot).
# Disables 2D/gun/crosshair identically to etl.x86_64 below and isolates fs_homepath.
while IFS=$'\t' read -r label map pos look _pitch _yaw; do
  [[ -z "$label" || "$label" == \#* ]] && continue
  echo "==> etgold $label"
  "$ETGOLD_BIN" --et-dir "$ET_DIR" --map "$map" --preset classic \
    --width "$WIDTH" --height "$HEIGHT" \
    --screenshot "$OUT/etgold/$label.png" --cam-pos "$pos" --cam-look "$look" \
    +set fs_homepath "$etgold_home" \
    +set cg_draw2D 0 +set cg_drawGun 0 +set cg_drawCrosshair 0 \
    +set cg_fov "$FOV" +set r_gamma "$GAMMA" +set r_intensity "$INTENSITY" \
    +set r_mapOverBrightBits "$MAP_OVERBRIGHT" >"$OUT/etgold/$label.log" 2>&1 || echo "WARN: etgold failed for $label" >&2
done <"$VIEWPOINTS"

# 2. etl.x86_64: one process per map; spectator `setviewpos` (eye position) + screenshotJPEG.
mkdir -p "$home/$MOD"
for map in $(awk -F'\t' '!/^#/ && NF >= 6 { print $2 }' "$VIEWPOINTS" | awk '!seen[$0]++'); do
  cfg="$home/$MOD/etgold_ab_$map.cfg"
  {
    echo "set r_fullscreen 0; set r_mode -1; set r_customwidth $WIDTH; set r_customheight $HEIGHT"
    echo "set cg_fov $FOV; set cg_draw2D 0; set cg_drawGun 0; set cg_drawCrosshair 0"
    echo "set com_maxfps 60; set s_volume 0; set r_gamma $GAMMA"
    awk -F'\t' -v map="$map" -v settle="$SETTLE_FRAMES" '
      !/^#/ && NF >= 6 && $2 == map {
        split($3, p, ",");
        printf "setviewpos %s %s %s %s %s 0 1\n", p[1], p[2], p[3], $5, $6;
        printf "wait %d\n", settle;
        printf "screenshotJPEG ab_%s\n", $1;
        printf "wait 30\n";
      }' "$VIEWPOINTS"
    echo "quit"
  } >"$cfg"
  echo "==> etl.x86_64 $map"
  timeout --signal=TERM --kill-after=10 300 \
    "$ETL" +set fs_basepath "$ET_DIR" +set fs_homepath "$home" +set fs_game "$MOD" \
      +set sv_pure 0 +set g_gametype "$GAMETYPE" +set r_intensity "$INTENSITY" \
      +set r_mapOverBrightBits "$MAP_OVERBRIGHT" +set r_overBrightBits 0 \
      +devmap "$map" +wait 400 +exec "etgold_ab_$map.cfg" \
      >"$OUT/etl/$map.log" 2>&1 || echo "WARN: etl exited non-zero for $map" >&2
done
find "$home" -name 'ab_*.jpg' -exec sh -c 'for f; do b=$(basename "$f" .jpg); cp "$f" "$0/${b#ab_}.jpg"; done' "$OUT/etl" {} +

# 3. Manifest + diff report / contact sheet.
: >"$OUT/manifest.tsv"
while IFS=$'\t' read -r label _rest; do
  [[ -z "$label" || "$label" == \#* ]] && continue
  printf '%s\t%s\t%s\n' "$label" "$OUT/etgold/$label.png" "$OUT/etl/$label.jpg" >>"$OUT/manifest.tsv"
done <"$VIEWPOINTS"
DIFF_ARGS=(diff "$OUT/manifest.tsv" --out "$OUT/report")
[[ -n "$MAX_MAE" ]] && DIFF_ARGS+=(--max-mae "$MAX_MAE")
cargo run -q -p etgold-client --example ab_diff -- "${DIFF_ARGS[@]}"
echo "Contact sheet: $OUT/report/contact_sheet.png (sign off against etl.x86_64 visually)"
