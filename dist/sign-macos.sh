#!/usr/bin/env bash
# Package, Developer-ID sign, notarize (`notarytool`), staple, and verify a
# macOS ETGold.app bundle + styled DMG, adapted from daccord's fail-closed macOS release flow.
#
# With the optional <output_zip>, ETGold.app is also notarized and stapled on its own and
# shipped as `etgold-macos-<arch>.zip` (ditto, no links / resource forks / extended attributes),
# the archive the in-app updater (`crates/etgold-update`) swaps in place of the installed
# bundle after `codesign --verify --deep --strict`.
#
# Usage:
#   dist/sign-macos.sh <binary_path> <app_version> <output_dmg> [output_zip]
#
# Required env vars:
#   APPLE_TEAM_ID, ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_P8_BASE64
#   (and Developer ID Application certificate already imported into the keychain)
set -euo pipefail

BINARY="${1:?usage: sign-macos.sh <binary_path> <app_version> <output_dmg> [output_zip]}"
APP_VERSION="${2:?missing app_version}"
DMG_OUTPUT="${3:?missing output_dmg}"
ZIP_OUTPUT="${4:-}"
BUNDLE_ID="${APP_BUNDLE_ID:-com.cattrall.etgold}"
ENTITLEMENTS="${MACOS_ENTITLEMENTS:-dist/macos/Release.entitlements}"
ICON_ICNS="dist/icons/ETGold.icns"
DMG_BG="dist/macos/dmg-background.png"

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
ATTACHED_DEV=""
detach_dmg() {
  local dev="${1:-}"
  local mnt="${2:-}"
  local target="${dev:-$mnt}"
  if [[ -z "$target" ]]; then
    return 0
  fi
  local attempt
  for attempt in 1 2 3 4 5; do
    if hdiutil detach "$target" 2>/dev/null; then
      return 0
    fi
    sleep 2
  done
  hdiutil detach -force "$target" 2>/dev/null || true
  if [[ -n "$mnt" && "$target" != "$mnt" && -d "$mnt" ]]; then
    hdiutil detach -force "$mnt" 2>/dev/null || true
  fi
  sleep 1
}
cleanup() {
  detach_dmg "${ATTACHED_DEV:-}" "${MOUNT:-}"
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

# Bundle legal compliance files and player-facing documentation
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
  <string>13.0</string>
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
if [[ ! -f "$ENTITLEMENTS" ]]; then
  echo "::error::Entitlements file not found: $ENTITLEMENTS" >&2
  exit 1
fi
plutil -lint "$ENTITLEMENTS"

# Fail-closed AMFI & signature audit. codesign --verify, notarytool, stapler, and spctl
# do not enforce AMFI's runtime provisioning-profile check for restricted entitlements, so
# we verify both the embedded entitlements and (when the host can run the binary's arch)
# a real launch through mac_vnode_check_signature.
verify_app_amfi() {
  local app="$1"
  local sig_info
  sig_info="$(codesign -dv --verbose=4 "$app" 2>&1)"

  if printf '%s\n' "$sig_info" | grep -q '^Signature=adhoc$'; then
    echo "::error::$app is ad-hoc signed." >&2
    exit 1
  fi
  if ! printf '%s\n' "$sig_info" | grep -Eq '^CodeDirectory .*flags=.*\(runtime\)'; then
    echo "::error::$app is missing the Hardened Runtime flag." >&2
    exit 1
  fi
  if ! printf '%s\n' "$sig_info" | grep -q '^Authority=Developer ID Application: '; then
    echo "::error::$app is not signed with a Developer ID Application certificate." >&2
    exit 1
  fi
  local team
  team="$(printf '%s\n' "$sig_info" | sed -n 's/^TeamIdentifier=//p')"
  if [[ "$team" != "$APPLE_TEAM_ID" ]]; then
    echo "::error::$app TeamIdentifier='$team' does not match expected APPLE_TEAM_ID='$APPLE_TEAM_ID'." >&2
    exit 1
  fi

  local ent_file="$WORK/entitlements-check.xml"
  local ent_err="$WORK/entitlements-check.err"
  if ! codesign -d --entitlements - --xml "$app" >"$ent_file" 2>"$ent_err"; then
    cat "$ent_err" >&2
    echo "::error::Failed to inspect embedded entitlements on $app." >&2
    exit 1
  fi

  python3 - "$app" "$ent_file" <<'PY'
import os
import plistlib
import sys

app_path, ent_path = sys.argv[1], sys.argv[2]
with open(ent_path, "rb") as fh:
    raw = fh.read().strip()

if not raw:
    entitlements = {}
else:
    try:
        entitlements = plistlib.loads(raw)
    except Exception as exc:
        print(f"::error::Failed to parse embedded entitlements for {app_path}: {exc}", file=sys.stderr)
        sys.exit(1)

if not isinstance(entitlements, dict):
    print(f"::error::Embedded entitlements for {app_path} are not a plist dictionary.", file=sys.stderr)
    sys.exit(1)

restricted_exact = {
    "keychain-access-groups",
    "com.apple.application-identifier",
    "aps-environment",
    "com.apple.security.application-groups",
    "com.apple.security.associated-domains",
}
restricted_prefixes = (
    "com.apple.developer.",
    "com.apple.security.ubiquity-",
)

restricted = sorted(
    key for key in entitlements
    if key in restricted_exact or key.startswith(restricted_prefixes)
)
profile_path = os.path.join(app_path, "Contents", "embedded.provisionprofile")
if restricted and not os.path.isfile(profile_path):
    keys = ", ".join(restricted)
    print(
        f"::error::{app_path} embeds restricted/profile-backed entitlement(s) [{keys}] "
        f"without Contents/embedded.provisionprofile. macOS AMFI will kill this app before "
        f"main() runs (Error Domain=AppleMobileFileIntegrityError Code=-413).",
        file=sys.stderr,
    )
    sys.exit(1)
PY

  local exe="$app/Contents/MacOS/etgold"
  if [[ ! -x "$exe" ]]; then
    echo "::error::Expected executable not found in bundle: $exe" >&2
    exit 1
  fi

  local host_arch binary_archs arch can_exec=0
  host_arch="$(uname -m)"
  binary_archs="$(lipo -archs "$exe" 2>/dev/null || true)"
  for arch in $binary_archs; do
    if [[ "$arch" == "$host_arch" ]]; then
      can_exec=1
      break
    fi
    if [[ "$host_arch" == "arm64" && "$arch" == "x86_64" ]] && /usr/bin/arch -x86_64 /usr/bin/true >/dev/null 2>&1; then
      can_exec=1
      break
    fi
  done

  if [[ "$can_exec" -eq 1 ]]; then
    local version_out
    if ! version_out="$("$exe" --version)"; then
      echo "::error::AMFI/launch smoke test failed for $exe --version (check entitlements and code signature)." >&2
      exit 1
    fi
    if [[ "$version_out" != ETGold\ * ]]; then
      echo "::error::Unexpected output from $exe --version: $version_out" >&2
      exit 1
    fi
    echo "    AMFI launch check passed ($binary_archs on $host_arch): $version_out"
  else
    echo "    Skipping AMFI launch check (cannot execute '$binary_archs' on '$host_arch'); restricted-entitlement audit passed."
  fi
}

echo "==> Signing ETGold.app with Developer ID + hardened runtime"
codesign --force --deep --options runtime --timestamp \
  --entitlements "$ENTITLEMENTS" \
  --sign "$IDENTITY" \
  "$APP_DIR"
codesign --verify --deep --strict --verbose=2 "$APP_DIR"
verify_app_amfi "$APP_DIR"

P8_PATH="$WORK/AuthKey_${ASC_KEY_ID}.p8"
(
  umask 077
  printf '%s' "$ASC_KEY_P8_BASE64" | base64 --decode > "$P8_PATH"
)
notarize() {
  xcrun notarytool submit "$1" \
    --key "$P8_PATH" \
    --key-id "$ASC_KEY_ID" \
    --issuer "$ASC_ISSUER_ID" \
    --wait
}

if [[ -n "$ZIP_OUTPUT" ]]; then
  echo "==> Notarizing ETGold.app for the in-place update archive"
  NOTARIZE_ZIP="$WORK/ETGold-notarize.zip"
  /usr/bin/ditto -c -k --keepParent "$APP_DIR" "$NOTARIZE_ZIP"
  notarize "$NOTARIZE_ZIP"
  xcrun stapler staple "$APP_DIR"
  xcrun stapler validate "$APP_DIR"
  codesign --verify --deep --strict --verbose=2 "$APP_DIR"
  spctl -a -t exec -vv "$APP_DIR"

  echo "==> Creating update archive: $ZIP_OUTPUT"
  rm -f "$ZIP_OUTPUT"
  /usr/bin/ditto -c -k --norsrc --noextattr --noacl --keepParent "$APP_DIR" "$ZIP_OUTPUT"

  # Verify exactly what the updater unpacks: a signed, stapled ETGold.app with no links.
  ZIP_CHECK="$WORK/zip-check"
  mkdir -p "$ZIP_CHECK"
  /usr/bin/ditto -x -k "$ZIP_OUTPUT" "$ZIP_CHECK"
  test -d "$ZIP_CHECK/ETGold.app"
  test -z "$(find "$ZIP_CHECK" -mindepth 1 -maxdepth 1 ! -name ETGold.app -print -quit)"
  if [[ -n "$(find "$ZIP_CHECK/ETGold.app" -type l -print -quit)" ]]; then
    echo "::error::ETGold.app contains symbolic links, which the in-app updater refuses." >&2
    exit 1
  fi
  codesign --verify --deep --strict --verbose=2 "$ZIP_CHECK/ETGold.app"
  xcrun stapler validate "$ZIP_CHECK/ETGold.app"
  spctl -a -t exec -vv "$ZIP_CHECK/ETGold.app"
  verify_app_amfi "$ZIP_CHECK/ETGold.app"
  ZIP_TEAM=$(codesign -dv --verbose=4 "$ZIP_CHECK/ETGold.app" 2>&1 | sed -n 's/^TeamIdentifier=//p')
  test "$ZIP_TEAM" = "$APPLE_TEAM_ID"
  echo "==> Update archive verified: $ZIP_OUTPUT (TeamIdentifier=$ZIP_TEAM)"
fi

echo "==> Creating styled DMG: $DMG_OUTPUT"
VOLNAME="ETGold ${APP_VERSION}"
STAGING="$WORK/dmg"
mkdir -p "$STAGING"
/usr/bin/ditto "$APP_DIR" "$STAGING/ETGold.app"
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

# Apply Finder window geometry, background image, and icon layout (non-fatal on headless runners)
MOUNT="$WORK/style-mount"
mkdir -p "$MOUNT"
if ATTACH_OUT="$(hdiutil attach -readwrite -noverify -noautoopen -mountpoint "$MOUNT" "$RW_DMG")"; then
  printf '%s\n' "$ATTACH_OUT"
  ATTACHED_DEV="$(printf '%s\n' "$ATTACH_OUT" | awk '/^\/dev\/disk[0-9]+[[:space:]]/ {print $1; exit}')"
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
  detach_dmg "$ATTACHED_DEV" "$MOUNT"
fi
ATTACHED_DEV=""
MOUNT=""

hdiutil convert "$RW_DMG" -format UDZO -imagekey zlib-level=9 -o "$DMG_OUTPUT"

echo "==> Signing DMG"
codesign --force --timestamp --sign "$IDENTITY" "$DMG_OUTPUT"

echo "==> Notarizing DMG via notarytool"
notarize "$DMG_OUTPUT"

echo "==> Stapling notarization ticket"
xcrun stapler staple "$DMG_OUTPUT"

echo "==> Verifying signed & notarized DMG + nested app"
codesign --verify --strict --verbose=2 "$DMG_OUTPUT"
xcrun stapler validate "$DMG_OUTPUT"
spctl -a -t open --context context:primary-signature -v "$DMG_OUTPUT"

MOUNT="$WORK/verify-mount"
mkdir -p "$MOUNT"
ATTACH_OUT="$(hdiutil attach -nobrowse -readonly -mountpoint "$MOUNT" "$DMG_OUTPUT")"
printf '%s\n' "$ATTACH_OUT"
ATTACHED_DEV="$(printf '%s\n' "$ATTACH_OUT" | awk '/^\/dev\/disk[0-9]+[[:space:]]/ {print $1; exit}')"
MOUNTED_APP=$(find "$MOUNT" -maxdepth 1 -name '*.app' -print -quit)
test -n "$MOUNTED_APP"
codesign --verify --deep --strict --verbose=2 "$MOUNTED_APP"
if [[ -n "$ZIP_OUTPUT" ]]; then
  xcrun stapler validate "$MOUNTED_APP"
fi
spctl -a -t exec -vv "$MOUNTED_APP"
verify_app_amfi "$MOUNTED_APP"
TEAM=$(codesign -dv --verbose=4 "$MOUNTED_APP" 2>&1 | sed -n 's/^TeamIdentifier=//p')
test "$TEAM" = "$APPLE_TEAM_ID"
echo "==> macOS signing, notarization, AMFI, and Gatekeeper verification passed (TeamIdentifier=$TEAM)."
