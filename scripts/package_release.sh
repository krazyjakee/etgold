#!/usr/bin/env bash
# Package a local native release archive for ETGold (without bundling proprietary .pk3 assets).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"
ARCH="$(uname -m)"
OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
DIST_NAME="etgold-${OS}-${ARCH}"
STAGE_DIR="$ROOT_DIR/dist/$DIST_NAME"

cargo build --release -p etgold-client --target-dir "$TARGET_DIR"

rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/docs"
cp "$TARGET_DIR/release/etgold-client" "$STAGE_DIR/etgold"
cp "$ROOT_DIR/README.md" "$STAGE_DIR/"
cp "$ROOT_DIR/docs/html/index.html" "$STAGE_DIR/docs/manual.html"

tar -czf "$ROOT_DIR/dist/${DIST_NAME}.tar.gz" -C "$ROOT_DIR/dist" "$DIST_NAME"
echo "Packaged release archive: $ROOT_DIR/dist/${DIST_NAME}.tar.gz"
