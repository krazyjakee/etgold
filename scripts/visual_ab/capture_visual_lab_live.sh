#!/usr/bin/env bash
# Thin wrapper over `scripts/scene.sh` + `scenes/visual_ab/visual_lab_live.toml` (#46).
#
# Runs the dynamic/combat Visual Lab sign-off matrix (players/lightgrid, combat debris,
# flamethrower shadows/flicker, grenade blast, Covert Ops smoke, and sky atmosphere) offline
# using synthetic entities (#43) and deterministic fixed-step time (#42) — no `etlded` needed.
#
# Usage: scripts/visual_ab/capture_visual_lab_live.sh [OUT_DIR] [extra scene.sh flags...]
# Env:   ETGOLD_ET_DIR (default ~/etlegacy), ETGOLD_AB_CARGO_PROFILE (default --release),
#        ETGOLD_AB_WIDTH/HEIGHT (default 1280x720), ETGOLD_VLL_TIMEOUT (default 600),
#        ETGOLD_KEEP_HOMEPATH=1.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="$ROOT_DIR/target/visual-lab-live"
if (($# > 0)) && [[ "$1" != -* ]]; then
  OUT="$1"
  shift
fi

WIDTH="${ETGOLD_AB_WIDTH:-1280}"
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
TIMEOUT="${ETGOLD_VLL_TIMEOUT:-600}"
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"

PROFILE_FLAG="--release"
if [[ "$CARGO_PROFILE" != "--release" ]]; then
  PROFILE_FLAG="--debug"
fi

mkdir -p "$OUT/report"

"$ROOT_DIR/scripts/scene.sh" "$ROOT_DIR/scenes/visual_ab/visual_lab_live.toml" \
  --out "$OUT" "$PROFILE_FLAG" --timeout "$TIMEOUT" --sheet "$@" \
  -- --width "$WIDTH" --height "$HEIGHT"

if [[ -s "$OUT/manifest.tsv" ]] && grep -qvE '^[[:space:]]*(#|$)' "$OUT/manifest.tsv"; then
  (cd "$ROOT_DIR" && cargo run -q $CARGO_PROFILE -p etgold-client-lib --example ab_diff -- \
    diff "$OUT/manifest.tsv" --out "$OUT/report" --thumb 426 --label-rows)
  echo "==> Diff contact sheet: $OUT/report/contact_sheet.png (report: $OUT/report/report.tsv)"
fi
echo "==> Contact sheet: $OUT/contact_sheet.png"
