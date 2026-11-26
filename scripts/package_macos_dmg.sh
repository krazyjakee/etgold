#!/usr/bin/env bash
# Build and package a macOS ETGold.app bundle, styled DMG, and update ZIP on macOS,
# with ad-hoc signing by default (for Gitea / local testing without Apple Developer ID
# credentials) and optional direct upload to a Gitea release (including draft releases).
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
#   --upload                  Upload .dmg, .zip, and updated SHA256SUMS.txt to Gitea release
#   --gitea-url <repo_url>    Gitea repo URL (default: derived from `git remote get-url origin`)
#   --tag <vX.Y.Z>            Release tag on Gitea (default: v<version>)
#   --token <token>           Gitea API token (default: $GITEA_TOKEN)
#   -h, --help                Show this help text
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

usage() {
  sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'
}

ARCH="x86_64"
APP_VERSION=""
MIN_MACOS="13.0"
BINARY=""
OUT_DIR="dist"
MODE="unsigned"
DO_UPLOAD=0
GITEA_REPO_URL=""
TAG_NAME=""
GITEA_TOKEN="${GITEA_TOKEN:-}"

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
    --upload)
      DO_UPLOAD=1
      shift
      ;;
    --gitea-url)
      GITEA_REPO_URL="${2:?missing value for --gitea-url}"
      shift 2
      ;;
    --tag)
      TAG_NAME="${2:?missing value for --tag}"
      shift 2
      ;;
    --token)
      GITEA_TOKEN="${2:?missing value for --token}"
      shift 2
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
if [[ -z "$TAG_NAME" ]]; then
  TAG_NAME="v${APP_VERSION}"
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

if (( DO_UPLOAD )); then
  if [[ -z "$GITEA_TOKEN" ]]; then
    echo "Error: --upload requires GITEA_TOKEN env var or --token <token>." >&2
    exit 1
  fi
  if [[ -z "$GITEA_REPO_URL" ]]; then
    GITEA_REPO_URL="$(git remote get-url origin | sed 's/\.git$//')"
  fi
  GITEA_REPO_URL="${GITEA_REPO_URL%/}"
  if [[ "$GITEA_REPO_URL" != http://* && "$GITEA_REPO_URL" != https://* ]]; then
    echo "Error: Gitea URL '$GITEA_REPO_URL' is not http(s):// (origin may be an SSH remote)." >&2
    echo "Pass --gitea-url http://<host>:<port>/<owner>/<repo> explicitly." >&2
    exit 1
  fi
  # Split http(s)://host[:port]/owner/repo into base URL + owner/repo
  REPO_SLUG="$(awk -F/ '{print $(NF-1) "/" $NF}' <<<"$GITEA_REPO_URL")"
  GITEA_ORIGIN="${GITEA_REPO_URL%/"$REPO_SLUG"}"
  API="${GITEA_ORIGIN}/api/v1/repos/${REPO_SLUG}/releases"

  echo
  echo "==> Looking up Gitea release ${TAG_NAME} at ${GITEA_REPO_URL}"
  # Search /releases directly so draft releases are found too.
  RELEASES_JSON="$(curl -fsSL -H "Authorization: token ${GITEA_TOKEN}" "${API}?limit=50")"
  RELEASE_ID="$(python3 - "$TAG_NAME" <<<"$RELEASES_JSON" <<'PY'
import json, sys
tag = sys.argv[1]
for rel in json.load(sys.stdin):
    if rel.get("tag_name") == tag:
        print(rel["id"])
        break
PY
)"
  if [[ -z "$RELEASE_ID" ]]; then
    echo "Error: no Gitea release (draft or published) found for tag '${TAG_NAME}'." >&2
    exit 1
  fi
  echo "==> Uploading assets to Gitea Release ID ${RELEASE_ID} (${TAG_NAME})"

  upload_asset() {
    local file_path="$1"
    local fname
    fname="$(basename "$file_path")"
    local assets_json old_id
    assets_json="$(curl -fsSL -H "Authorization: token ${GITEA_TOKEN}" "${API}/${RELEASE_ID}/assets")"
    old_id="$(python3 - "$fname" <<<"$assets_json" <<'PY'
import json, sys
name = sys.argv[1]
for asset in json.load(sys.stdin):
    if asset.get("name") == name:
        print(asset["id"])
        break
PY
)"
    if [[ -n "$old_id" ]]; then
      echo "    Removing previous ${fname} (asset ${old_id})"
      curl -fsSL -X DELETE -H "Authorization: token ${GITEA_TOKEN}" \
        "${API}/${RELEASE_ID}/assets/${old_id}" >/dev/null
    fi
    echo "    Uploading ${fname}..."
    curl -fsSL -X POST \
      -H "Authorization: token ${GITEA_TOKEN}" \
      -F "attachment=@${file_path}" \
      "${API}/${RELEASE_ID}/assets?name=${fname}" >/dev/null
  }

  upload_asset "$DMG_OUTPUT"
  upload_asset "$ZIP_OUTPUT"

  # Merge SHA-256 hashes into SHA256SUMS.txt on the release.
  SUMS_WORK="$(mktemp -d)"
  EXISTING_SUMS_URL="$(curl -fsSL -H "Authorization: token ${GITEA_TOKEN}" "${API}/${RELEASE_ID}/assets" | python3 -c '
import json, sys
for asset in json.load(sys.stdin):
    if asset.get("name") == "SHA256SUMS.txt":
        print(asset.get("browser_download_url", ""))
        break
')"
  EXISTING_SUMS_FILE="$SUMS_WORK/existing.txt"
  : > "$EXISTING_SUMS_FILE"
  if [[ -n "$EXISTING_SUMS_URL" ]]; then
    curl -fsSL -H "Authorization: token ${GITEA_TOKEN}" "$EXISTING_SUMS_URL" -o "$EXISTING_SUMS_FILE" || true
  fi
  NEW_SUMS_FILE="$SUMS_WORK/SHA256SUMS.txt"
  DMG_HASH="$(shasum -a 256 "$DMG_OUTPUT" | awk '{print $1}')"
  ZIP_HASH="$(shasum -a 256 "$ZIP_OUTPUT" | awk '{print $1}')"
  python3 - "$EXISTING_SUMS_FILE" "$NEW_SUMS_FILE" \
    "$(basename "$DMG_OUTPUT")" "$DMG_HASH" \
    "$(basename "$ZIP_OUTPUT")" "$ZIP_HASH" <<'PY'
import sys
existing_path, out_path, dmg_name, dmg_hash, zip_name, zip_hash = sys.argv[1:7]
entries = {}
with open(existing_path, "r", encoding="utf-8") as fh:
    for line in fh:
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) == 2:
            entries[parts[1].lstrip("*")] = parts[0].lower()
entries[dmg_name] = dmg_hash.lower()
entries[zip_name] = zip_hash.lower()
with open(out_path, "w", encoding="utf-8") as fh:
    for name in sorted(entries):
        fh.write(f"{entries[name]}  {name}\n")
PY
  upload_asset "$NEW_SUMS_FILE"
  rm -rf "$SUMS_WORK"

  echo "==> Upload complete: ${GITEA_REPO_URL}/releases"
fi
