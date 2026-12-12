#!/usr/bin/env bash
# Thin wrapper over `scripts/scene.sh` + `scenes/visual_ab/classic_ab.toml` (#46).
#
# Captures ETGold (--preset classic) in a single batch via `scripts/scene.sh`, then optionally
# captures matching reference stills from stock ET:Legacy (`etl.x86_64`) and diffs them with
# `ab_diff diff` (`$OUT/report/contact_sheet.png`, `$OUT/report/report.tsv`).
#
# Usage: scripts/visual_ab/capture_classic_ab.sh [OUT_DIR] [VIEWPOINTS.tsv]
# Env:   ETGOLD_ET_DIR (default ~/etlegacy), ETGOLD_ETL, ETGOLD_SKIP_ETL=1,
#        ETGOLD_AB_CARGO_PROFILE (default --release), ETGOLD_AB_WIDTH/HEIGHT (default 1280x720),
#        ETGOLD_AB_FOV (default 90), ETGOLD_AB_MAX_MAE, ETGOLD_KEEP_HOMEPATH=1.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETL="${ETGOLD_ETL:-$ET_DIR/etl.x86_64}"
MOD="${ETGOLD_AB_MOD:-legacy}"
OUT="${1:-$ROOT_DIR/target/visual-ab}"
VIEWPOINTS="${2:-}"
WIDTH="${ETGOLD_AB_WIDTH:-1280}"
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
FOV="${ETGOLD_AB_FOV:-90}"
SETTLE_FRAMES="${ETGOLD_AB_SETTLE_FRAMES:-150}"
MAX_MAE="${ETGOLD_AB_MAX_MAE:-}"
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"
GAMMA="${ETGOLD_AB_GAMMA:-1.3}"
INTENSITY="${ETGOLD_AB_INTENSITY:-1}"
MAP_OVERBRIGHT="${ETGOLD_AB_MAP_OVERBRIGHT_BITS:-2}"
GAMETYPE="${ETGOLD_AB_GAMETYPE:-2}"

SCENE_FILE="$ROOT_DIR/scenes/visual_ab/classic_ab.toml"
PROFILE_FLAG="--release"
if [[ "$CARGO_PROFILE" != "--release" ]]; then
  PROFILE_FLAG="--debug"
fi

TMP_ROOT="$(mktemp -d -t etgold-classic-ab-XXXXXX)"
cleanup() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$TMP_ROOT"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT/etgold" "$OUT/etl" "$OUT/report"

# If a custom VIEWPOINTS.tsv was provided, synthesize a matching temporary scene file.
if [[ -n "$VIEWPOINTS" ]]; then
  [[ -s "$VIEWPOINTS" ]] || { echo "ERROR: viewpoints file missing or empty: $VIEWPOINTS" >&2; exit 1; }
  SCENE_FILE="$TMP_ROOT/custom_classic_ab.toml"
  python3 -I - "$VIEWPOINTS" "$SCENE_FILE" "$WIDTH" "$HEIGHT" "$FOV" "$GAMMA" "$INTENSITY" "$MAP_OVERBRIGHT" <<'PY'
import sys
from pathlib import Path

vp_path, out_path = Path(sys.argv[1]), Path(sys.argv[2])
width, height, fov = int(sys.argv[3]), int(sys.argv[4]), float(sys.argv[5])
gamma, intensity, mob = float(sys.argv[6]), int(sys.argv[7]), int(sys.argv[8])

lines = [
    'preset = "classic"',
    f"width = {width}",
    f"height = {height}",
    (
        "cvars = { cg_draw2D = 0, cg_drawGun = 0, cg_drawCrosshair = 0, "
        f"cg_fov = {fov:g}, r_gamma = {gamma:g}, r_intensity = {intensity}, "
        f"r_mapOverBrightBits = {mob}, s_volume = 0, con_notifytime = 0, con_numNotifies = 0 }}"
    ),
    "",
    "[settle]",
    "frames = 16",
    "",
    "[time]",
    "frozen_ms = 12000",
    "seed = 7",
    "",
]
count = 0
for raw in vp_path.read_text(encoding="utf-8").splitlines():
    s = raw.strip()
    if not s or s.startswith("#"):
        continue
    cols = raw.split("\t")
    if len(cols) < 4:
        continue
    label, map_name, pos_s, look_s = cols[0].strip(), cols[1].strip(), cols[2].strip(), cols[3].strip()
    px, py, pz = [float(v) for v in pos_s.split(",")]
    lx, ly, lz = [float(v) for v in look_s.split(",")]
    lines += [
        "[[shot]]",
        f'name = "{label}"',
        f'map = "{map_name}"',
        f"pos = [{px}, {py}, {pz}]",
        f"look = [{lx}, {ly}, {lz}]",
        f"fov = {fov:g}",
        "",
    ]
    count += 1
if count == 0:
    sys.exit(f"ERROR: no valid viewpoints in {vp_path}")
out_path.write_text("\n".join(lines), encoding="utf-8")
PY
fi

# 1. Capture ETGold Classic stills in a single launch via scripts/scene.sh.
"$ROOT_DIR/scripts/scene.sh" "$SCENE_FILE" \
  --out "$OUT/etgold" "$PROFILE_FLAG" --sheet \
  -- --width "$WIDTH" --height "$HEIGHT" \
     +set cg_fov "$FOV" +set r_gamma "$GAMMA" +set r_intensity "$INTENSITY" \
     +set r_mapOverBrightBits "$MAP_OVERBRIGHT"

if [[ -n "${ETGOLD_SKIP_ETL:-}" ]] || [[ ! -x "$ETL" ]]; then
  echo "==> ETGold contact sheet: $OUT/etgold/contact_sheet.png (ET:Legacy skipped or not found at $ETL)"
  exit 0
fi

# 2. Capture stock ET:Legacy reference stills at identical poses using an isolated fs_homepath.
ETL_VP="$VIEWPOINTS"
if [[ -z "$ETL_VP" ]]; then
  ETL_VP="$TMP_ROOT/viewpoints.tsv"
  awk -F'\t' '!/^[[:space:]]*#/ && NF >= 9 { printf "%s\t%s\t%s\t%s\t%s\t%s\n", $1, $2, $6, $7, $8, $9 }' \
    "$ROOT_DIR/scripts/gallery/viewpoints.tsv" >"$ETL_VP"
fi

etl_home="$TMP_ROOT/etl_home"
mkdir -p "$etl_home/$MOD"
for map in $(awk -F'\t' '!/^#/ && NF >= 6 { print $2 }' "$ETL_VP" | awk '!seen[$0]++'); do
  cfg="$etl_home/$MOD/etgold_ab_$map.cfg"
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
      }' "$ETL_VP"
    echo "quit"
  } >"$cfg"
  echo "==> etl.x86_64 $map"
  timeout --signal=TERM --kill-after=10 300 \
    "$ETL" +set fs_basepath "$ET_DIR" +set fs_homepath "$etl_home" +set fs_game "$MOD" \
      +set sv_pure 0 +set g_gametype "$GAMETYPE" +set r_intensity "$INTENSITY" \
      +set r_mapOverBrightBits "$MAP_OVERBRIGHT" +set r_overBrightBits 0 \
      +devmap "$map" +wait 400 +exec "etgold_ab_$map.cfg" \
      >"$OUT/etl/$map.log" 2>&1 || echo "WARN: etl exited non-zero for $map" >&2
done
find "$etl_home" -name 'ab_*.jpg' -exec sh -c 'for f; do b=$(basename "$f" .jpg); cp "$f" "$0/${b#ab_}.jpg"; done' "$OUT/etl" {} +

# 3. Diff ETGold vs ET:Legacy via ab_diff.
: >"$OUT/manifest.tsv"
while IFS=$'\t' read -r label _rest; do
  [[ -z "$label" || "$label" == \#* ]] && continue
  printf '%s\t%s\t%s\n' "$label" "$OUT/etgold/$label.png" "$OUT/etl/$label.jpg" >>"$OUT/manifest.tsv"
done <"$ETL_VP"

DIFF_ARGS=(diff "$OUT/manifest.tsv" --out "$OUT/report" --label-rows)
[[ -n "$MAX_MAE" ]] && DIFF_ARGS+=(--max-mae "$MAX_MAE")
(cd "$ROOT_DIR" && cargo run -q $CARGO_PROFILE -p etgold-client-lib --example ab_diff -- "${DIFF_ARGS[@]}")
echo "Contact sheet: $OUT/report/contact_sheet.png"
