#!/usr/bin/env bash
# Thin wrapper over `scripts/scene.sh` + `scenes/visual_ab/visual_lab.toml` (#46).
#
# Stages procedural CC0 PBR sidecars (`ab_diff pbr-sidecar-fixture`) into an isolated temp
# seed homepath, captures the Visual Lab still-view feature matrix in a single launch via
# `scripts/scene.sh`, and builds an on/off/4x-heatmap diff report from `<out>/manifest.tsv`.
#
# Usage: scripts/visual_ab/capture_visual_lab.sh [OUT_DIR] [extra scene.sh flags...]
# Env:   ETGOLD_ET_DIR (default ~/etlegacy), ETGOLD_AB_CARGO_PROFILE (default --release),
#        ETGOLD_AB_WIDTH/HEIGHT (default 1280x720), ETGOLD_VL_TIMEOUT (default 600),
#        ETGOLD_KEEP_HOMEPATH=1.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
OUT="$ROOT_DIR/target/visual-lab"
if (($# > 0)) && [[ "$1" != -* ]]; then
  OUT="$1"
  shift
fi

WIDTH="${ETGOLD_AB_WIDTH:-1280}"
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
TIMEOUT="${ETGOLD_VL_TIMEOUT:-600}"
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"

PROFILE_FLAG="--release"
if [[ "$CARGO_PROFILE" != "--release" ]]; then
  PROFILE_FLAG="--debug"
fi

SEED_HOME="$(mktemp -d -t etgold-vl-seed-XXXXXX)"
cleanup() {
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$SEED_HOME"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT/report"

# Generate procedural CC0 PBR normal-map sidecars for `r_expPbrSidecars` into the isolated seed.
echo "==> Generating procedural CC0 PBR sidecar fixture"
(cd "$ROOT_DIR" && cargo run -q $CARGO_PROFILE -p etgold-client-lib --example ab_diff -- \
  pbr-sidecar-fixture --et-dir "$ET_DIR" --maps oasis,goldrush,radar,battery --per-map 8 \
  --out "$SEED_HOME/etgold_pbr" >"$OUT/sidecars.tsv")

# Run the Visual Lab still-view matrix via scripts/scene.sh.
ETGOLD_SCENE_SEED_HOME="$SEED_HOME" \
  "$ROOT_DIR/scripts/scene.sh" "$ROOT_DIR/scenes/visual_ab/visual_lab.toml" \
  --out "$OUT" "$PROFILE_FLAG" --timeout "$TIMEOUT" --sheet "$@" \
  -- --width "$WIDTH" --height "$HEIGHT"

# Build the per-variant off-vs-on diff report & 4x heatmap contact sheet from manifest.tsv.
if [[ -s "$OUT/manifest.tsv" ]] && grep -qvE '^[[:space:]]*(#|$)' "$OUT/manifest.tsv"; then
  (cd "$ROOT_DIR" && cargo run -q $CARGO_PROFILE -p etgold-client-lib --example ab_diff -- \
    diff "$OUT/manifest.tsv" --out "$OUT/report" --thumb 426 --label-rows)
  echo "==> Visual Lab diff sheet: $OUT/report/contact_sheet.png (report: $OUT/report/report.tsv)"
fi
echo "==> Visual Lab grid sheet: $OUT/contact_sheet.png"
