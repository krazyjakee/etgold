#!/usr/bin/env bash
# Builds every mods/*/pack.toml and built-in world directory under maps/* into
# <out_dir>/*.pk3 with etgold-modkit (see mods/README.md and maps/*/README.md).
# Exits successfully without output files when there are no packs or worlds.
#
# Usage: scripts/build_mod_packs.sh [--release] [out_dir]   (default: dist/mods)
#   --release   Skip work-in-progress worlds not yet shipped in tagged releases.
set -euo pipefail

release_only=0
out_dir="dist/mods"
out_dir_set=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --release)
      release_only=1
      ;;
    -h|--help)
      echo "Usage: scripts/build_mod_packs.sh [--release] [out_dir]"
      exit 0
      ;;
    -*)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
    *)
      if [ "$out_dir_set" -ne 0 ]; then
        echo "Unexpected argument: $1" >&2
        exit 2
      fi
      out_dir="$1"
      out_dir_set=1
      ;;
  esac
  shift
done

cd "$(dirname "$0")/.."

shopt -s nullglob
packs=()
for manifest in mods/*/pack.toml; do
  packs+=("$(dirname "$manifest")")
done

for world_dir in maps/*/; do
  world_dir="${world_dir%/}"
  case "$(basename "$world_dir")" in
    ironvalley)
      packs+=("$world_dir")
      ;;
    dublonisland)
      # Keep building in CI to catch regressions, but omit from releases until ready.
      if [ "$release_only" -eq 0 ] && [ -f "$world_dir/pack.toml" ]; then
        packs+=("$world_dir")
      fi
      ;;
    *)
      if [ -f "$world_dir/pack.toml" ]; then
        packs+=("$world_dir")
      fi
      ;;
  esac
done

if [ "${#packs[@]}" -eq 0 ]; then
  echo "No mod packs under mods/ or worlds under maps/; nothing to build."
  exit 0
fi

cargo run --quiet -p etgold-modkit -- build "${packs[@]}" --out "$out_dir"
