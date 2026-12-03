#!/usr/bin/env bash
# Builds every mods/*/pack.toml and built-in world directory under maps/* into
# <out_dir>/*.pk3 with etgold-modkit (see mods/README.md and maps/*/README.md).
# Exits successfully without output files when there are no packs or worlds.
#
# Usage: scripts/build_mod_packs.sh [out_dir]   (default: dist/mods)
set -euo pipefail

out_dir="${1:-dist/mods}"
cd "$(dirname "$0")/.."

shopt -s nullglob
packs=()
for manifest in mods/*/pack.toml; do
  packs+=("$(dirname "$manifest")")
done

for world_dir in maps/*/; do
  world_dir="${world_dir%/}"
  case "$(basename "$world_dir")" in
    tank_arena|iron_valley)
      packs+=("$world_dir")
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
