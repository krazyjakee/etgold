#!/usr/bin/env bash
# Build and package a macOS ETGold.app bundle, styled DMG, and update ZIP on macOS,
# with ad-hoc signing by default (for local testing without Apple Developer ID
# credentials).
#
# Can be run on either an Intel Mac or an Apple Silicon Mac — targeting Intel Mac
# (`x86_64-apple-darwin`) by default.
#
# Usage:
#   ./scripts/package_macos_dmg.sh [options]
#
# Options:
#   --arch <x86_64|aarch64>   Target macOS CPU architecture (default: x86_64)
#   --version <X.Y.Z>         App version (default: workspace version in Cargo.toml)
#   --min-macos <ver>         MACOSX_DEPLOYMENT_TARGET & LSMinimumSystemVersion (default: 13.0)
#   --binary <path>           Skip cargo build and package an existing Mach-O binary
#   --out-dir <dir>           Output directory for .dmg and .zip (default: dist)
#   --unsigned                Ad-hoc sign ETGold.app without Developer ID / notarization (default)
#   --sign                    Delegate to dist/sign-macos.sh (requires Apple Developer ID env vars)
#   -h, --help                Show this help text
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

usage() {
  sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

ARCH="x86_64"
APP_VERSION=""
MIN_MACOS="13.0"
BINARY=""
OUT_DIR="dist"
MODE="unsigned"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      ARCH="${2:?missing value for --arch}"
      shift 2
      ;;
    --version)
      APP_VERSION="${2:?missing value for --version}"
      shift 2
      ;;
    --min-macos)
      MIN_MACOS="${2:?missing value for --min-macos}"
      shift 2
      ;;
    --binary)
      BINARY="${2:?missing value for --binary}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:?missing value for --out-dir}"
      shift 2
      ;;
    --unsigned)
      MODE="unsigned"
      shift
      ;;
    --sign)
      MODE="sign"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "Error: scripts/package_macos_dmg.sh must be run on macOS (uses hdiutil, codesign, plutil, ditto)." >&2
  exit 1
fi

case "$ARCH" in
  x86_64)
    RUST_TARGET="x86_64-apple-darwin"
    LIPO_ARCH="x86_64"
    ;;
  aarch64)
    RUST_TARGET="aarch64-apple-darwin"
    LIPO_ARCH="arm64"
    ;;
  *)
    echo "Error: unsupported --arch '$ARCH' (expected 'x86_64' or 'aarch64')." >&2
    exit 2
    ;;
esac

if [[ -z "$APP_VERSION" ]]; then
  APP_VERSION="$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)"
fi

ARTIFACT_BASE="etgold-macos-${ARCH}"
mkdir -p "$OUT_DIR"
OUT_DIR_ABS="$(cd "$OUT_DIR" && pwd)"
DMG_OUTPUT="${OUT_DIR_ABS}/${ARTIFACT_BASE}.dmg"
ZIP_OUTPUT="${OUT_DIR_ABS}/${ARTIFACT_BASE}.zip"

if [[ -z "$BINARY" ]]; then
  if ! command -v cargo >/dev/null 2>&1 || ! command -v rustup >/dev/null 2>&1; then
    echo "Error: rustup and cargo are required to build ETGold (install from https://rustup.rs)." >&2
    exit 1
  fi
  echo "==> Ensuring Rust target ${RUST_TARGET} is installed"
  rustup target add "$RUST_TARGET"

  echo "==> Building etgold-client (${RUST_TARGET}, release, MACOSX_DEPLOYMENT_TARGET=${MIN_MACOS})"
  export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
  cargo build --release -p etgold-client --target "$RUST_TARGET"

  TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
  BINARY="${TARGET_DIR}/${RUST_TARGET}/release/etgold-client"
fi

if [[ ! -f "$BINARY" ]]; then
  echo "Error: binary not found at $BINARY" >&2
  exit 1
fi

ARCHS_FOUND="$(lipo -archs "$BINARY" 2>/dev/null || true)"
if [[ -n "$ARCHS_FOUND" ]] && ! grep -qw "$LIPO_ARCH" <<<"$ARCHS_FOUND"; then
  echo "Error: binary $BINARY has architecture '$ARCHS_FOUND', expected '$LIPO_ARCH'." >&2
  exit 1
fi
echo "==> Verified binary architecture: ${BINARY} (${ARCHS_FOUND:-unknown})"

if [[ "$MODE" == "sign" ]]; then
  echo "==> Delegating to dist/sign-macos.sh for Developer ID signing & notarization"
  ./dist/sign-macos.sh "$BINARY" "$APP_VERSION" "$DMG_OUTPUT" "$ZIP_OUTPUT"
else
  BUNDLE_ID="${APP_BUNDLE_ID:-com.cattrall.etgold}"
  ENTITLEMENTS="${MACOS_ENTITLEMENTS:-dist/macos/Release.entitlements}"
  ICON_ICNS="dist/icons/ETGold.icns"
  DMG_BG="dist/macos/dmg-background.png"

  WORK="$(mktemp -d)"
  MOUNT=""
  cleanup() {
    if [[ -n "${MOUNT:-}" ]] && [[ -d "$MOUNT" ]]; then
      hdiutil detach "$MOUNT" 2>/dev/null || hdiutil detach -force "$MOUNT" 2>/dev/null || true
    fi
    rm -rf "$WORK"
  }
  trap cleanup EXIT

  APP_DIR="$WORK/ETGold.app"
  mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
  cp "$BINARY" "$APP_DIR/Contents/MacOS/etgold"
  chmod +x "$APP_DIR/Contents/MacOS/etgold"

  if [[ -f "$ICON_ICNS" ]]; then
    cp "$ICON_ICNS" "$APP_DIR/Contents/Resources/ETGold.icns"
  fi
  for doc in LICENSE THIRD_PARTY_LICENSES.md CHANGELOG.md; do
    [[ -f "$doc" ]] && cp "$doc" "$APP_DIR/Contents/Resources/"
  done
  if [[ -f crates/etgold-client/assets/fonts/OFL.txt ]]; then
    cp crates/etgold-client/assets/fonts/OFL.txt "$APP_DIR/Contents/Resources/OFL.txt"
  fi
  if [[ -f docs/QUICKSTART.md ]]; then
    cp docs/QUICKSTART.md "$APP_DIR/Contents/Resources/QUICKSTART.md"
  fi
  if [[ -f docs/html/index.html ]]; then
    cp docs/html/index.html "$APP_DIR/Contents/Resources/manual.html"
  fi

  cat > "$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>ETGold</string>
  <key>CFBundleExecutable</key>
  <string>etgold</string>
  <key>CFBundleIconFile</key>
  <string>ETGold</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>ETGold</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.games</string>
  <key>LSMinimumSystemVersion</key>
  <string>${MIN_MACOS}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSHumanReadableCopyright</key>
  <string>Copyright © ETGold Contributors. Licensed under GNU GPL v3.0 or later.</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
      <key>CFBundleURLName</key>
      <string>Wolfenstein: Enemy Territory Server Link</string>
      <key>CFBundleURLSchemes</key>
      <array>
        <string>et</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
PLIST

  plutil -lint "$APP_DIR/Contents/Info.plist"
  xattr -cr "$APP_DIR" 2>/dev/null || true

  echo "==> Ad-hoc signing ETGold.app (unsigned/testing build)"
  codesign --force --deep --sign - \
    --entitlements "$ENTITLEMENTS" \
    "$APP_DIR"
  codesign --verify --deep --strict --verbose=2 "$APP_DIR"

  echo "==> Creating update archive: ${ZIP_OUTPUT}"
  rm -f "$ZIP_OUTPUT"
  /usr/bin/ditto -c -k --norsrc --noextattr --noacl --keepParent "$APP_DIR" "$ZIP_OUTPUT"

  echo "==> Creating styled DMG: ${DMG_OUTPUT}"
  VOLNAME="ETGold ${APP_VERSION}"
  STAGING="$WORK/dmg"
  mkdir -p "$STAGING"
  cp -R "$APP_DIR" "$STAGING/"
  ln -s /Applications "$STAGING/Applications"
  if [[ -f "$DMG_BG" ]]; then
    mkdir -p "$STAGING/.background"
    cp "$DMG_BG" "$STAGING/.background/background.png"
  fi
  if [[ -f "$ICON_ICNS" ]]; then
    cp "$ICON_ICNS" "$STAGING/.VolumeIcon.icns"
  fi

  RW_DMG="$WORK/etgold-rw.dmg"
  rm -f "$RW_DMG" "$DMG_OUTPUT"
  hdiutil create -volname "$VOLNAME" -srcfolder "$STAGING" -ov -format UDRW "$RW_DMG"

  MOUNT="$WORK/style-mount"
  mkdir -p "$MOUNT"
  if hdiutil attach -readwrite -noverify -noautoopen -mountpoint "$MOUNT" "$RW_DMG"; then
    if command -v SetFile >/dev/null 2>&1 && [[ -f "$MOUNT/.VolumeIcon.icns" ]]; then
      SetFile -a C "$MOUNT" || true
    fi
    if command -v osascript >/dev/null 2>&1; then
      osascript <<APPLESCRIPT || true
tell application "Finder"
  tell disk "${VOLNAME}"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set bounds of container window to {160, 120, 820, 520}
    set viewOptions to the icon view options of container window
    set arrangement of viewOptions to not arranged
    set icon size of viewOptions to 96
    set background picture of viewOptions to file ".background:background.png"
    set position of item "ETGold.app" of container window to {185, 220}
    set position of item "Applications" of container window to {475, 220}
    close
    open
    update without registering applications
    delay 1
  end tell
end tell
APPLESCRIPT
    fi
    sync
    hdiutil detach "$MOUNT" || hdiutil detach -force "$MOUNT" || true
  fi
  MOUNT=""

  hdiutil convert "$RW_DMG" -format UDZO -imagekey zlib-level=9 -o "$DMG_OUTPUT"

  echo "==> Verifying DMG and bundled ETGold.app"
  hdiutil verify "$DMG_OUTPUT"
  MOUNT="$WORK/verify-mount"
  mkdir -p "$MOUNT"
  hdiutil attach -nobrowse -readonly -mountpoint "$MOUNT" "$DMG_OUTPUT"
  test -x "$MOUNT/ETGold.app/Contents/MacOS/etgold"
  codesign --verify --deep --strict --verbose=2 "$MOUNT/ETGold.app"
  MOUNTED_ARCHS="$(lipo -archs "$MOUNT/ETGold.app/Contents/MacOS/etgold")"
  grep -qw "$LIPO_ARCH" <<<"$MOUNTED_ARCHS"
  hdiutil detach "$MOUNT" || hdiutil detach -force "$MOUNT" || true
  MOUNT=""
fi

echo
echo "==> Packaged macOS (${ARCH}) artifacts:"
(cd "$OUT_DIR_ABS" && shasum -a 256 "$(basename "$DMG_OUTPUT")" "$(basename "$ZIP_OUTPUT")")
if [[ "$MODE" == "unsigned" ]]; then
  echo
  echo "Note: This is an ad-hoc signed build (not notarized)."
  echo "On macOS, after dragging ETGold.app to /Applications, clear quarantine if prompted:"
  echo "  xattr -cr /Applications/ETGold.app"
fi
