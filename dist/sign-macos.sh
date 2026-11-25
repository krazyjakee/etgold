#!/usr/bin/env bash
# Package, Developer-ID sign, notarize (`notarytool`), staple, and verify a
# macOS ETGold.app bundle + DMG, adapted from daccord's fail-closed macOS release flow.
#
# Usage:
#   dist/sign-macos.sh <binary_path> <app_version> <output_dmg>
#
# Required env vars:
#   APPLE_TEAM_ID, ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_P8_BASE64
#   (and Developer ID Application certificate already imported into the keychain)
set -euo pipefail

BINARY="${1:?usage: sign-macos.sh <binary_path> <app_version> <output_dmg>}"
APP_VERSION="${2:?missing app_version}"
DMG_OUTPUT="${3:?missing output_dmg}"
BUNDLE_ID="${APP_BUNDLE_ID:-com.cattrall.etgold}"
ENTITLEMENTS="${MACOS_ENTITLEMENTS:-dist/macos/Release.entitlements}"

: "${APPLE_TEAM_ID:?set APPLE_TEAM_ID}"
: "${ASC_KEY_ID:?set ASC_KEY_ID}"
: "${ASC_ISSUER_ID:?set ASC_ISSUER_ID}"
: "${ASC_KEY_P8_BASE64:?set ASC_KEY_P8_BASE64}"

IDENTITY=$(security find-identity -v -p codesigning | awk -F'"' '/Developer ID Application/ {print $2; exit}')
if [[ -z "$IDENTITY" ]]; then
  echo "::error::No 'Developer ID Application' certificate found in keychain." >&2
  exit 1
fi
echo "Using signing identity: $IDENTITY"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

APP_DIR="$WORK/ETGold.app"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BINARY" "$APP_DIR/Contents/MacOS/etgold"
chmod +x "$APP_DIR/Contents/MacOS/etgold"
cp README.md "$APP_DIR/Contents/Resources/"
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
  <key>CFBundleExecutable</key>
  <string>etgold</string>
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
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

echo "==> Signing ETGold.app with Developer ID + hardened runtime"
codesign --force --deep --options runtime --timestamp \
  --entitlements "$ENTITLEMENTS" \
  --sign "$IDENTITY" \
  "$APP_DIR"
codesign --verify --deep --strict --verbose=2 "$APP_DIR"

echo "==> Creating DMG: $DMG_OUTPUT"
STAGING="$WORK/dmg"
mkdir -p "$STAGING"
cp -R "$APP_DIR" "$STAGING/"
ln -s /Applications "$STAGING/Applications"
rm -f "$DMG_OUTPUT"
hdiutil create -volname "ETGold ${APP_VERSION}" -srcfolder "$STAGING" -ov -format UDZO "$DMG_OUTPUT"

echo "==> Signing DMG"
codesign --force --timestamp --sign "$IDENTITY" "$DMG_OUTPUT"

echo "==> Notarizing DMG via notarytool"
P8_PATH="$WORK/AuthKey_${ASC_KEY_ID}.p8"
umask 077
printf '%s' "$ASC_KEY_P8_BASE64" | base64 --decode > "$P8_PATH"
xcrun notarytool submit "$DMG_OUTPUT" \
  --key "$P8_PATH" \
  --key-id "$ASC_KEY_ID" \
  --issuer "$ASC_ISSUER_ID" \
  --wait

echo "==> Stapling notarization ticket"
xcrun stapler staple "$DMG_OUTPUT"

echo "==> Verifying signed & notarized DMG + nested app"
codesign --verify --strict --verbose=2 "$DMG_OUTPUT"
xcrun stapler validate "$DMG_OUTPUT"
spctl -a -t open --context context:primary-signature -v "$DMG_OUTPUT"

MOUNT="$WORK/verify-mount"
mkdir -p "$MOUNT"
hdiutil attach -nobrowse -readonly -mountpoint "$MOUNT" "$DMG_OUTPUT"
trap 'hdiutil detach "$MOUNT" 2>/dev/null || true; rm -rf "$WORK"' EXIT
MOUNTED_APP=$(find "$MOUNT" -maxdepth 1 -name '*.app' -print -quit)
test -n "$MOUNTED_APP"
codesign --verify --deep --strict --verbose=2 "$MOUNTED_APP"
spctl -a -t exec -vv "$MOUNTED_APP"
TEAM=$(codesign -dv --verbose=4 "$MOUNTED_APP" 2>&1 | sed -n 's/^TeamIdentifier=//p')
test "$TEAM" = "$APPLE_TEAM_ID"
echo "==> macOS signing, notarization, and Gatekeeper verification passed (TeamIdentifier=$TEAM)."
