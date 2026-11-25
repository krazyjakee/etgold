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
chmod +x "$STAGE_DIR/etgold"

# Legal compliance & player-facing documentation
cp "$ROOT_DIR/LICENSE" "$STAGE_DIR/"
cp "$ROOT_DIR/crates/etgold-client/assets/fonts/OFL.txt" "$STAGE_DIR/OFL.txt"
cp "$ROOT_DIR/THIRD_PARTY_LICENSES.md" "$STAGE_DIR/"
cp "$ROOT_DIR/CHANGELOG.md" "$STAGE_DIR/"
cp "$ROOT_DIR/docs/QUICKSTART.md" "$STAGE_DIR/QUICKSTART.md"
cp "$ROOT_DIR/docs/html/index.html" "$STAGE_DIR/docs/manual.html"

# Linux desktop integration assets
if [[ "$OS" == "linux" ]]; then
  cp "$ROOT_DIR/dist/linux/install.sh" "$STAGE_DIR/install.sh"
  chmod +x "$STAGE_DIR/install.sh"
  mkdir -p "$STAGE_DIR/share/applications" \
           "$STAGE_DIR/share/metainfo" \
           "$STAGE_DIR/share/icons/hicolor/scalable/apps"
  cp "$ROOT_DIR/dist/linux/etgold.desktop" "$STAGE_DIR/share/applications/"
  cp "$ROOT_DIR/dist/linux/com.cattrall.etgold.metainfo.xml" "$STAGE_DIR/share/metainfo/"
  cp "$ROOT_DIR/dist/icons/etgold.svg" "$STAGE_DIR/share/icons/hicolor/scalable/apps/etgold.svg"
  cp -R "$ROOT_DIR/dist/icons/hicolor/." "$STAGE_DIR/share/icons/hicolor/"
fi

tar -czf "$ROOT_DIR/dist/${DIST_NAME}.tgz" -C "$ROOT_DIR/dist" "$DIST_NAME"
echo "Packaged release archive: $ROOT_DIR/dist/${DIST_NAME}.tgz"
