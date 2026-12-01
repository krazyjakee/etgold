#!/usr/bin/env bash
# Builds every mods/*/pack.toml into <out_dir>/<name>_v<version>.pk3 with etgold-modkit
# (see mods/README.md). Exits successfully without output files when there are no packs.
#
# Usage: scripts/build_mod_packs.sh [out_dir]   (default: dist/mods)
set -euo pipefail

out_dir="${1:-dist/mods}"
cd "$(dirname "$0")/.."

shopt -s nullglob
manifests=(mods/*/pack.toml)
if [ "${#manifests[@]}" -eq 0 ]; then
  echo "No mod packs under mods/; nothing to build."
  exit 0
fi

packs=()
for manifest in "${manifests[@]}"; do
  packs+=("$(dirname "$manifest")")
done
cargo run --quiet -p etgold-modkit -- build "${packs[@]}" --out "$out_dir"
