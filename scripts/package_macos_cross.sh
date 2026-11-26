#!/usr/bin/env bash
# Cross-build, ad-hoc sign, and package ETGold for macOS (x86_64 Intel and/or
# aarch64 Apple Silicon) on Linux x86_64, producing both:
#   - etgold-macos-<arch>.dmg  (real HFS+ compressed UDIF UDZO disk image)
#   - etgold-macos-<arch>.zip  (ETGold.app zip compatible with crates/etgold-update)
#
# Required environment variables:
#   SDKROOT            Path to extracted MacOSX*.sdk (from scripts/prepare_macos_cross.py)
#   ETGOLD_RCODESIGN   Path to rcodesign binary (default: rcodesign on PATH)
#   ETGOLD_HFSPLUS     Path to libdmg-hfsplus `hfsplus` binary
#   ETGOLD_DMG         Path to libdmg-hfsplus `dmg` binary
#
# Usage:
#   ./scripts/package_macos_cross.sh --arch x86_64 --version 0.1.0 --out-dir dist
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

ARCH="x86_64"
APP_VERSION=""
MIN_MACOS="12.0"
OUT_DIR="dist"
CLANG_BIN="${ETGOLD_MACOS_CLANG:-clang}"
RCODESIGN_BIN="${ETGOLD_RCODESIGN:-rcodesign}"
HFSPLUS_BIN="${ETGOLD_HFSPLUS:-}"
DMG_BIN="${ETGOLD_DMG:-}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      ARCH="${2:?missing --arch}"
      shift 2
      ;;
    --version)
      APP_VERSION="${2:?missing --version}"
      shift 2
      ;;
    --min-macos)
      MIN_MACOS="${2:?missing --min-macos}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:?missing --out-dir}"
      shift 2
      ;;
    --hfsplus)
      HFSPLUS_BIN="${2:?missing --hfsplus}"
      shift 2
      ;;
    --dmg)
      DMG_BIN="${2:?missing --dmg}"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

: "${SDKROOT:?Set SDKROOT to an extracted Apple MacOSX.sdk}"
[[ -d "$SDKROOT" ]] || { echo "Error: SDKROOT is not a directory: $SDKROOT" >&2; exit 1; }
[[ -n "$HFSPLUS_BIN" && -x "$HFSPLUS_BIN" ]] || { echo "Error: set --hfsplus / ETGOLD_HFSPLUS to executable hfsplus" >&2; exit 1; }
[[ -n "$DMG_BIN" && -x "$DMG_BIN" ]] || { echo "Error: set --dmg / ETGOLD_DMG to executable dmg" >&2; exit 1; }

if [[ -z "$APP_VERSION" ]]; then
  APP_VERSION="$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)"
fi

case "$ARCH" in
  x86_64)
    RUST_TARGET="x86_64-apple-darwin"
    CLANG_ARCH="x86_64"
    EXPECTED_CPUTYPE="0x01000007"
    TARGET_ENV_UPPER="X86_64_APPLE_DARWIN"
    TARGET_ENV_LOWER="x86_64_apple_darwin"
    ;;
  aarch64)
    RUST_TARGET="aarch64-apple-darwin"
    CLANG_ARCH="arm64"
    EXPECTED_CPUTYPE="0x0100000c"
    TARGET_ENV_UPPER="AARCH64_APPLE_DARWIN"
    TARGET_ENV_LOWER="aarch64_apple_darwin"
    ;;
  *)
    echo "Error: unsupported --arch '$ARCH' (expected x86_64 or aarch64)" >&2
    exit 2
    ;;
esac

RUST_SYSROOT="$(rustc --print sysroot)"
RUST_HOST="$(rustc -vV | sed -n 's/^host: //p')"
RUST_LLD="${ETGOLD_MACOS_LLD:-$RUST_SYSROOT/lib/rustlib/$RUST_HOST/bin/rust-lld}"
[[ -x "$RUST_LLD" ]] || { echo "Error: rust-lld not found at $RUST_LLD" >&2; exit 1; }

MKFS_HFSPLUS="$(command -v mkfs.hfsplus || echo /usr/sbin/mkfs.hfsplus)"
[[ -x "$MKFS_HFSPLUS" ]] || { echo "Error: mkfs.hfsplus not found (install hfsprogs)" >&2; exit 1; }

for tool in cargo rustc rustup python3 7z "$CLANG_BIN" "$RCODESIGN_BIN"; do
  command -v "$tool" >/dev/null || { echo "Error: missing required tool: $tool" >&2; exit 1; }
done

mkdir -p "$OUT_DIR"
OUT_DIR_ABS="$(cd "$OUT_DIR" && pwd)"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Build Clang + bundled rust-lld (ld64.lld) wrapper script.
WRAPPERS="$WORK/cross-tools"
mkdir -p "$WRAPPERS"
ln -sf "$(realpath "$RUST_LLD")" "$WRAPPERS/ld64.lld"
CLANG_PATH="$(command -v "$CLANG_BIN")"
SDK_ABS="$(realpath "$SDKROOT")"
SDK_VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["Version"])' "$SDK_ABS/SDKSettings.json")"

WRAPPER="$WRAPPERS/${RUST_TARGET}-clang"
cat > "$WRAPPER" <<EOF
#!/usr/bin/env bash
set -euo pipefail
compile_only=0
for arg in "\$@"; do
  case "\$arg" in
    -c|-S|-E|-M|-MM) compile_only=1 ;;
  esac
done
if (( compile_only )); then
  exec "${CLANG_PATH}" -target "${CLANG_ARCH}-apple-macos${MIN_MACOS}" -isysroot "${SDK_ABS}" -Wno-unused-command-line-argument "\$@"
else
  exec "${CLANG_PATH}" -target "${CLANG_ARCH}-apple-macos${MIN_MACOS}" -isysroot "${SDK_ABS}" -fuse-ld="${WRAPPERS}/ld64.lld" -Wl,-platform_version,macos,"${MIN_MACOS}","${SDK_VERSION}" -Wno-unused-command-line-argument "\$@"
fi
EOF
chmod +x "$WRAPPER"

LLVM_AR="$(command -v llvm-ar || command -v ar)"

export SDKROOT="$SDK_ABS"
export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
export "CARGO_TARGET_${TARGET_ENV_UPPER}_LINKER=$WRAPPER"
export "CC_${TARGET_ENV_LOWER}=$WRAPPER"
export "AR_${TARGET_ENV_LOWER}=$LLVM_AR"

echo "==> Installing Rust target ${RUST_TARGET}"
rustup target add "$RUST_TARGET"

echo "==> Cross-building etgold-client (${RUST_TARGET}, release, macOS ${MIN_MACOS}+)"
cargo build --release -p etgold-client --target "$RUST_TARGET"

TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BINARY="${TARGET_DIR}/${RUST_TARGET}/release/etgold-client"
[[ -f "$BINARY" ]] || { echo "Error: built binary not found at $BINARY" >&2; exit 1; }

# Verify Mach-O 64-bit magic and expected CPU architecture.
python3 - "$BINARY" "$EXPECTED_CPUTYPE" <<'PY'
import struct, sys
path, expected = sys.argv[1], int(sys.argv[2], 16)
with open(path, "rb") as fh:
    magic, cputype = struct.unpack("<II", fh.read(8))
assert magic == 0xFEEDFACF, f"Not a 64-bit Mach-O binary (magic={magic:#x})"
assert cputype == expected, f"Unexpected Mach-O cputype {cputype:#x}, expected {expected:#x}"
print(f"==> Verified 64-bit Mach-O binary: {path} (cputype={cputype:#x})")
PY

# Assemble ETGold.app bundle.
APP_STAGE="$WORK/app-stage"
APP_DIR="$APP_STAGE/ETGold.app"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BINARY" "$APP_DIR/Contents/MacOS/etgold"
chmod 0755 "$APP_DIR/Contents/MacOS/etgold"
printf 'APPL????' > "$APP_DIR/Contents/PkgInfo"

if [[ -f dist/icons/ETGold.icns ]]; then
  cp dist/icons/ETGold.icns "$APP_DIR/Contents/Resources/ETGold.icns"
fi
for doc in LICENSE THIRD_PARTY_LICENSES.md CHANGELOG.md; do
  [[ -f "$doc" ]] && cp "$doc" "$APP_DIR/Contents/Resources/"
done
[[ -f crates/etgold-client/assets/fonts/OFL.txt ]] && cp crates/etgold-client/assets/fonts/OFL.txt "$APP_DIR/Contents/Resources/OFL.txt"
[[ -f docs/QUICKSTART.md ]] && cp docs/QUICKSTART.md "$APP_DIR/Contents/Resources/QUICKSTART.md"
[[ -f docs/html/index.html ]] && cp docs/html/index.html "$APP_DIR/Contents/Resources/manual.html"

BUNDLE_ID="${APP_BUNDLE_ID:-com.cattrall.etgold}"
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

# Validate Info.plist syntax via Python plistlib.
python3 -c 'import plistlib, sys; plistlib.load(open(sys.argv[1], "rb"))' "$APP_DIR/Contents/Info.plist"

echo "==> Ad-hoc signing ETGold.app with rcodesign"
"$RCODESIGN_BIN" -C /dev/null sign \
  --code-signature-flags runtime \
  --entitlements-xml-file dist/macos/Release.entitlements \
  --timestamp-url none \
  "$APP_DIR"

ARTIFACT_BASE="etgold-macos-${ARCH}"
ZIP_OUTPUT="${OUT_DIR_ABS}/${ARTIFACT_BASE}.zip"
DMG_OUTPUT="${OUT_DIR_ABS}/${ARTIFACT_BASE}.dmg"

echo "==> Creating update archive: ${ZIP_OUTPUT}"
python3 - "$APP_STAGE" "$ZIP_OUTPUT" <<'PY'
import os, stat, sys, zipfile
from pathlib import Path

stage = Path(sys.argv[1])
out_zip = Path(sys.argv[2])
out_zip.unlink(missing_ok=True)
with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for root, dirs, files in os.walk(stage):
        dirs.sort()
        files.sort()
        for name in files:
            full = Path(root) / name
            assert not full.is_symlink(), f"Unexpected symlink in app bundle: {full}"
            rel = full.relative_to(stage).as_posix()
            st = full.stat()
            mode = 0o100755 if (st.st_mode & stat.S_IXUSR) else 0o100644
            info = zipfile.ZipInfo(rel)
            info.create_system = 3  # Unix
            info.external_attr = mode << 16
            zf.writestr(info, full.read_bytes(), compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
with zipfile.ZipFile(out_zip, "r") as zf:
    assert zf.testzip() is None
    exe_info = zf.getinfo("ETGold.app/Contents/MacOS/etgold")
    assert (exe_info.external_attr >> 16) & 0o111, "Executable bit missing in ZIP"
print(f"==> Verified ZIP archive: {out_zip}")
PY

echo "==> Creating HFS+ compressed UDIF DMG: ${DMG_OUTPUT}"
APP_MB="$(du -sm "$APP_DIR" | awk '{print $1}')"
IMG_MB=$(( APP_MB + 32 ))
if (( IMG_MB < 48 )); then
  IMG_MB=48
fi
RAW_IMG="$WORK/raw-hfsplus.img"
dd if=/dev/zero of="$RAW_IMG" bs=1M count="$IMG_MB" status=none
"$MKFS_HFSPLUS" -v "ETGold ${APP_VERSION}" "$RAW_IMG" >/dev/null

# Populate HFS+ filesystem in userspace (no mount / root required).
"$HFSPLUS_BIN" "$RAW_IMG" addall "$APP_STAGE" /
"$HFSPLUS_BIN" "$RAW_IMG" chmod 0755 /ETGold.app/Contents/MacOS/etgold
"$HFSPLUS_BIN" "$RAW_IMG" symlink /Applications /Applications
if [[ -f dist/icons/ETGold.icns ]]; then
  "$HFSPLUS_BIN" "$RAW_IMG" add dist/icons/ETGold.icns /.VolumeIcon.icns
fi
"$HFSPLUS_BIN" "$RAW_IMG" ls /ETGold.app/Contents/MacOS | grep -qw "etgold" || {
  echo "Error: /ETGold.app/Contents/MacOS/etgold missing from HFS+ volume" >&2
  exit 1
}

rm -f "$DMG_OUTPUT"
"$DMG_BIN" "$RAW_IMG" "$DMG_OUTPUT"

echo "==> Verifying DMG integrity with 7z"
7z t "$DMG_OUTPUT" >/dev/null
7z l "$DMG_OUTPUT" | grep -q "ETGold.app" || {
  echo "Error: ETGold.app not found inside $DMG_OUTPUT" >&2
  exit 1
}

echo "==> Packaged ${ARCH} macOS release artifacts:"
ls -lh "$DMG_OUTPUT" "$ZIP_OUTPUT"
