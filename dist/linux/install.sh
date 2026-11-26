#!/usr/bin/env bash
# User-level Linux desktop installer for ETGold (no root required).
# Installs the binary, hicolor icons, .desktop launcher, AppStream metadata,
# and registers the et:// server link URI handler.
#
# Usage:
#   ./install.sh            Install into ~/.local
#   ./install.sh --uninstall Remove ETGold desktop integration and binary
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="${HOME}/.local/bin"

if [[ "${1:-}" == "--uninstall" ]]; then
  rm -f "$BIN_DIR/etgold"
  rm -f "$PREFIX/applications/etgold.desktop"
  rm -f "$PREFIX/metainfo/com.cattrall.etgold.metainfo.xml"
  rm -f "$PREFIX/icons/hicolor/scalable/apps/etgold.svg"
  for sz in 16 32 48 64 128 256 512; do
    rm -f "$PREFIX/icons/hicolor/${sz}x${sz}/apps/etgold.png"
  done
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$PREFIX/applications" || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$PREFIX/icons/hicolor" || true
  echo "ETGold uninstalled from $BIN_DIR and $PREFIX."
  exit 0
fi

if [[ ! -x "$SCRIPT_DIR/etgold" ]]; then
  echo "error: expected executable '$SCRIPT_DIR/etgold' alongside install.sh" >&2
  exit 1
fi

install -Dm755 "$SCRIPT_DIR/etgold" "$BIN_DIR/etgold"
install -Dm644 "$SCRIPT_DIR/share/applications/etgold.desktop" "$PREFIX/applications/etgold.desktop"
install -Dm644 "$SCRIPT_DIR/share/metainfo/com.cattrall.etgold.metainfo.xml" "$PREFIX/metainfo/com.cattrall.etgold.metainfo.xml"

if [[ -f "$SCRIPT_DIR/share/icons/hicolor/scalable/apps/etgold.svg" ]]; then
  install -Dm644 "$SCRIPT_DIR/share/icons/hicolor/scalable/apps/etgold.svg" \
    "$PREFIX/icons/hicolor/scalable/apps/etgold.svg"
fi
for sz in 16 32 48 64 128 256 512; do
  src="$SCRIPT_DIR/share/icons/hicolor/${sz}x${sz}/apps/etgold.png"
  if [[ -f "$src" ]]; then
    install -Dm644 "$src" "$PREFIX/icons/hicolor/${sz}x${sz}/apps/etgold.png"
  fi
done

# Point Exec= at absolute path if ~/.local/bin is not in the desktop session's PATH.
# Quote and escape paths containing whitespace or XDG Desktop Entry Exec reserved characters.
desktop_file="$PREFIX/applications/etgold.desktop"
tmp_desktop="$(mktemp "${desktop_file}.XXXXXX")"
trap 'rm -f "$tmp_desktop"' EXIT
EXEC_BIN="${BIN_DIR}/etgold" awk '
  BEGIN {
    bin = ENVIRON["EXEC_BIN"]
    if (bin ~ /[[:space:]"'\''\\`$><~|&;*?#()]/) {
      out = ""
      for (i = 1; i <= length(bin); i++) {
        c = substr(bin, i, 1)
        if (c == "\\") out = out "\\\\\\\\"
        else if (c == "\"" || c == "$" || c == "`") out = out "\\\\" c
        else out = out c
      }
      exec_line = "Exec=\"" out "\" %u"
    } else {
      exec_line = "Exec=" bin " %u"
    }
  }
  $0 == "Exec=etgold %u" { print exec_line; next }
  { print }
' "$desktop_file" > "$tmp_desktop"
mv -f "$tmp_desktop" "$desktop_file"
chmod 644 "$desktop_file"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$PREFIX/applications" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$PREFIX/icons/hicolor" || true
command -v xdg-mime >/dev/null 2>&1 && xdg-mime default etgold.desktop x-scheme-handler/et || true

echo "ETGold installed!"
echo "  Binary:   $BIN_DIR/etgold"
echo "  Launcher: $PREFIX/applications/etgold.desktop"
echo "  URI:      et:// handler registered"
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
  echo "  Note: add '$BIN_DIR' to your PATH to invoke 'etgold' from any terminal."
fi
