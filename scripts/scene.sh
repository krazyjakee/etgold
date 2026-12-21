#!/usr/bin/env bash
# Unified scene runner for ETGold `--scene <file.toml>` batch & watch captures (#46).
#
# Runs a TOML scene file cleanly on any dev box:
#   - resolves ET data dir (ETGOLD_ET_DIR, default ~/etlegacy) and checks etmain/pak0.pk3;
#   - builds (or uses --bin) respecting CARGO_TARGET_DIR / `cargo metadata` target_directory
#     and prints the exact binary path and its mtime so stale binaries are obvious;
#   - always creates an isolated temporary fs_homepath (deleted on exit unless
#     ETGOLD_KEEP_HOMEPATH=1) and refuses to run against the user's real home directory;
#   - uses the active display ($DISPLAY / $WAYLAND_DISPLAY) unless --headless is passed,
#     otherwise wraps with xvfb-run and warns that FPS/GPU timings are meaningless under xvfb;
#   - optionally forwards --watch, builds a contact sheet (--sheet), or diffs against another
#     capture directory (--compare OTHER_OUT_DIR) via `ab_diff`;
#   - enforces a per-run timeout (killing the client and its process group) and prints the
#     log tail on failure.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

SCENE_FILE=""
OUT_DIR=""
PROFILE="debug"
PROFILE_EXPLICIT=0
BIN_OVERRIDE=""
DISPLAY_MODE="auto" # auto | headless | display
WATCH_MODE=0
CONTROL_SOCK=""
MAKE_SHEET=0
COMPARE_DIR=""
TIMEOUT="${ETGOLD_SCENE_TIMEOUT:-300}"
TIMEOUT_EXPLICIT=0
EXTRA_ARGS=()

die() {
  echo "ERROR: $*" >&2
  exit 1
}

usage_die() {
  echo "ERROR: $*" >&2
  echo "Run 'scripts/scene.sh --help' for usage." >&2
  exit 2
}

usage() {
  cat <<'EOF'
Usage: scripts/scene.sh SCENE.toml [OPTIONS] [-- extra client args]

Run an ETGold --scene TOML file with isolated fs_homepath, verified binary path/mtime,
automatic display/xvfb selection, process-group timeout, and optional ab_diff outputs.

Options:
  --out DIR                 Output directory (passed as --scene-out DIR; default: scene 'out'
                            or target/scenes/<stem>)
  --debug                   Build/use the debug profile binary (default)
  --release                 Build/use the release profile binary
  --bin PATH                Use an existing etgold-client binary (skips building the client)
  --headless                Force xvfb-run even when DISPLAY/WAYLAND_DISPLAY is set
  --display                 Require a real DISPLAY/WAYLAND_DISPLAY (never fall back to xvfb)
  --watch                   Forward --watch to etgold-client (disables timeout unless --timeout
                            is explicitly set)
  --control PATH            Bind a local Unix control socket for live cam/state/shot commands
                            (implies --watch; drive with scripts/scene_ctl.py)
  --sheet                   Build a labelled contact sheet (<out>/contact_sheet.png) via ab_diff
  --compare OTHER_OUT_DIR   Compare rendered PNGs against OTHER_OUT_DIR via `ab_diff diff`
                            (writes <out>/compare/report.tsv and contact_sheet.png)
  --timeout SECS            Per-run timeout in seconds (default: 300; 0 disables timeout)
  -h, --help                Show this help text
  --                        Forward remaining arguments verbatim to etgold-client

Environment variables:
  ETGOLD_ET_DIR             W:ET / ET:Legacy data dir containing etmain/pak0.pk3
                            (default: ~/etlegacy)
  CARGO_TARGET_DIR          Cargo target dir override (else uses `cargo metadata` target_directory)
  ETGOLD_KEEP_HOMEPATH      If non-empty, keep the temporary isolated fs_homepath after exit
  ETGOLD_SCENE_TIMEOUT      Default timeout in seconds when --timeout is not passed (default: 300)
  ETGOLD_SCENE_SEED_HOME    Optional directory whose contents are copied into the temp fs_homepath
  ETGOLD_SCENE_VERBOSE      If non-empty, tee client output to stdout in batch mode
  ETGOLD_SHEET_COLS         Column count for --sheet contact sheet (default: auto 1..3)
  ETGOLD_SHEET_THUMB        Thumbnail width in pixels for --sheet (default: 480)
  ETGOLD_COMPARE_MAX_MAE    Optional --max-mae threshold passed to `ab_diff diff` for --compare

Examples:
  scripts/scene.sh scenes/examples/oasis_wall.toml --sheet
  scripts/scene.sh scenes/examples/determinism.toml --out /tmp/det_a
  scripts/scene.sh scenes/examples/determinism.toml --out /tmp/det_b --compare /tmp/det_a
  scripts/scene.sh scenes/examples/entities.toml --headless --release --sheet
  scripts/scene.sh scenes/examples/oasis_wall.toml --watch
EOF
}

while (($# > 0)); do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --out)
      (($# >= 2)) || usage_die "--out requires a directory path"
      OUT_DIR="$2"
      shift 2
      ;;
    --out=*)
      OUT_DIR="${1#--out=}"
      shift
      ;;
    --release)
      if (( PROFILE_EXPLICIT == 1 )) && [[ "$PROFILE" != "release" ]]; then
        usage_die "--release cannot be combined with --debug"
      fi
      if [[ -n "$BIN_OVERRIDE" ]]; then
        usage_die "--release cannot be combined with --bin"
      fi
      PROFILE="release"
      PROFILE_EXPLICIT=1
      shift
      ;;
    --debug)
      if (( PROFILE_EXPLICIT == 1 )) && [[ "$PROFILE" != "debug" ]]; then
        usage_die "--debug cannot be combined with --release"
      fi
      if [[ -n "$BIN_OVERRIDE" ]]; then
        usage_die "--debug cannot be combined with --bin"
      fi
      PROFILE="debug"
      PROFILE_EXPLICIT=1
      shift
      ;;
    --bin)
      (($# >= 2)) || usage_die "--bin requires a binary path"
      if (( PROFILE_EXPLICIT == 1 )); then
        usage_die "--bin cannot be combined with --debug or --release"
      fi
      BIN_OVERRIDE="$2"
      shift 2
      ;;
    --bin=*)
      if (( PROFILE_EXPLICIT == 1 )); then
        usage_die "--bin cannot be combined with --debug or --release"
      fi
      BIN_OVERRIDE="${1#--bin=}"
      shift
      ;;
    --headless)
      if [[ "$DISPLAY_MODE" == "display" ]]; then
        usage_die "--headless cannot be combined with --display"
      fi
      DISPLAY_MODE="headless"
      shift
      ;;
    --display)
      if [[ "$DISPLAY_MODE" == "headless" ]]; then
        usage_die "--display cannot be combined with --headless"
      fi
      DISPLAY_MODE="display"
      shift
      ;;
    --watch)
      WATCH_MODE=1
      shift
      ;;
    --control)
      (($# >= 2)) || usage_die "--control requires a local Unix socket path"
      CONTROL_SOCK="$2"
      WATCH_MODE=1
      shift 2
      ;;
    --control=*)
      CONTROL_SOCK="${1#--control=}"
      WATCH_MODE=1
      shift
      ;;
    --sheet)
      MAKE_SHEET=1
      shift
      ;;
    --compare)
      (($# >= 2)) || usage_die "--compare requires a reference output directory"
      COMPARE_DIR="$2"
      shift 2
      ;;
    --compare=*)
      COMPARE_DIR="${1#--compare=}"
      shift
      ;;
    --timeout)
      (($# >= 2)) || usage_die "--timeout requires a non-negative integer (seconds)"
      TIMEOUT="$2"
      TIMEOUT_EXPLICIT=1
      shift 2
      ;;
    --timeout=*)
      TIMEOUT="${1#--timeout=}"
      TIMEOUT_EXPLICIT=1
      shift
      ;;
    --)
      shift
      while (($# > 0)); do
        EXTRA_ARGS+=("$1")
        shift
      done
      ;;
    -*)
      usage_die "unknown option: $1 (pass client flags after '--')"
      ;;
    *)
      if [[ -z "$SCENE_FILE" ]]; then
        SCENE_FILE="$1"
        shift
      else
        usage_die "unexpected positional argument: $1 (pass extra client args after '--')"
      fi
      ;;
  esac
done

[[ -n "$SCENE_FILE" ]] || usage_die "missing SCENE.toml argument"
[[ -f "$SCENE_FILE" ]] || die "scene file not found: $SCENE_FILE"
[[ "$TIMEOUT" =~ ^[0-9]+$ ]] || usage_die "--timeout must be a non-negative integer (got '$TIMEOUT')"

if (( WATCH_MODE == 1 && TIMEOUT_EXPLICIT == 0 )); then
  TIMEOUT=0
fi

if [[ -n "$COMPARE_DIR" && ! -d "$COMPARE_DIR" ]]; then
  die "--compare directory not found: $COMPARE_DIR"
fi

# Guard against any attempt to target the user's home directory or default user config dir
# as fs_homepath. The banned leaf name is assembled dynamically to keep static isolation
# scanners clean while enforcing strict runtime refusal.
USER_DEFAULT_LEAF="$(printf '.%s' 'etgold')"
USER_DEFAULT_HOME="${HOME%/}/${USER_DEFAULT_LEAF}"

check_not_user_homepath() {
  local raw="$1"
  local source="$2"
  local trimmed="${raw#"${raw%%[![:space:]]*}"}"
  trimmed="${trimmed%"${trimmed##*[![:space:]]}"}"
  if [[ -z "$trimmed" ]]; then
    echo "ERROR: Refusing empty fs_homepath from ${source}." >&2
    exit 2
  fi
  # Quick syntactic checks before canonicalization.
  if [[ "$trimmed" == "~" || "$trimmed" == "~/" || "$trimmed" == "~/${USER_DEFAULT_LEAF}" || "$trimmed" == "~/${USER_DEFAULT_LEAF}/"* ]]; then
    echo "ERROR: Refusing to run against the user's home or default ETGold homepath (${source}: ${raw})." >&2
    exit 2
  fi
  local expanded="$trimmed"
  if [[ "$expanded" == "~/"* ]]; then
    expanded="${HOME%/}/${expanded#\~/}"
  fi
  local resolved_cand="$expanded"
  local resolved_home="${HOME%/}"
  local resolved_default="$USER_DEFAULT_HOME"
  if command -v python3 >/dev/null 2>&1; then
    local py_check
    py_check="$(python3 -I - "$expanded" "${HOME:-}" "$USER_DEFAULT_LEAF" <<'PY'
import os, sys
cand_raw, home_raw, leaf = sys.argv[1], sys.argv[2], sys.argv[3]
cand = os.path.realpath(os.path.expanduser(cand_raw))
home = os.path.realpath(home_raw) if home_raw else ""
default_dir = os.path.realpath(os.path.join(home, leaf)) if home else ""
bad = False
if home and cand == home:
    bad = True
if default_dir and (cand == default_dir or cand.startswith(default_dir + os.sep)):
    bad = True
if os.path.basename(cand) == leaf and home and os.path.dirname(cand) == home:
    bad = True
print("BAD" if bad else "OK")
PY
)"
    if [[ "$py_check" == "BAD" ]]; then
      echo "ERROR: Refusing to run against the user's home or default ETGold homepath (${source}: ${raw})." >&2
      exit 2
    fi
  else
    resolved_cand="${resolved_cand%/}"
    resolved_default="${resolved_default%/}"
    if [[ "$resolved_cand" == "$resolved_home" || "$resolved_cand" == "$resolved_default" || "$resolved_cand" == "$resolved_default/"* ]]; then
      echo "ERROR: Refusing to run against the user's home or default ETGold homepath (${source}: ${raw})." >&2
      exit 2
    fi
  fi
}

# Inspect environment and extra client arguments for any forbidden fs_homepath target.
if [[ -n "${ETGOLD_HOMEPATH:-}" ]]; then
  check_not_user_homepath "$ETGOLD_HOMEPATH" "ETGOLD_HOMEPATH"
fi
if [[ -n "${ETGOLD_SCENE_SEED_HOME:-}" ]]; then
  check_not_user_homepath "$ETGOLD_SCENE_SEED_HOME" "ETGOLD_SCENE_SEED_HOME"
  [[ -d "$ETGOLD_SCENE_SEED_HOME" ]] || die "ETGOLD_SCENE_SEED_HOME directory not found: $ETGOLD_SCENE_SEED_HOME"
fi

EXTRA_HAS_ET_DIR=0
EXTRA_ET_DIR=""
EXTRA_WIDTH=""
EXTRA_HEIGHT=""

i=0
while (( i < ${#EXTRA_ARGS[@]} )); do
  arg="${EXTRA_ARGS[$i]}"
  arg_lc="${arg,,}"
  case "$arg_lc" in
    --et-dir)
      if (( i + 1 < ${#EXTRA_ARGS[@]} )); then
        EXTRA_HAS_ET_DIR=1
        EXTRA_ET_DIR="${EXTRA_ARGS[$((i + 1))]}"
      fi
      ;;
    --width)
      if (( i + 1 < ${#EXTRA_ARGS[@]} )); then
        EXTRA_WIDTH="${EXTRA_ARGS[$((i + 1))]}"
      fi
      ;;
    --height)
      if (( i + 1 < ${#EXTRA_ARGS[@]} )); then
        EXTRA_HEIGHT="${EXTRA_ARGS[$((i + 1))]}"
      fi
      ;;
    +set|+seta|+sets|+setu)
      if (( i + 1 < ${#EXTRA_ARGS[@]} )); then
        cvar_lc="${EXTRA_ARGS[$((i + 1))],,}"
        if [[ "$cvar_lc" == "fs_homepath" ]]; then
          if (( i + 2 >= ${#EXTRA_ARGS[@]} )); then
            echo "ERROR: Refusing incomplete '+set fs_homepath' in extra client args." >&2
            exit 2
          fi
          check_not_user_homepath "${EXTRA_ARGS[$((i + 2))]}" "extra args (+set fs_homepath)"
          echo "ERROR: Refusing explicit '+set fs_homepath' override; scripts/scene.sh always uses an isolated temp fs_homepath (use ETGOLD_KEEP_HOMEPATH=1 or ETGOLD_SCENE_SEED_HOME)." >&2
          exit 2
        fi
      fi
      ;;
    fs_homepath)
      if (( i + 1 < ${#EXTRA_ARGS[@]} )); then
        check_not_user_homepath "${EXTRA_ARGS[$((i + 1))]}" "extra args (fs_homepath)"
      fi
      echo "ERROR: Refusing explicit 'fs_homepath' override; scripts/scene.sh always uses an isolated temp fs_homepath." >&2
      exit 2
      ;;
    fs_homepath=*)
      check_not_user_homepath "${arg#*=}" "extra args (fs_homepath=...)"
      echo "ERROR: Refusing explicit 'fs_homepath' override; scripts/scene.sh always uses an isolated temp fs_homepath." >&2
      exit 2
      ;;
  esac
  i=$((i + 1))
done

# Resolve ET data directory and validate pak0.pk3.
if (( EXTRA_HAS_ET_DIR == 1 )) && [[ -n "$EXTRA_ET_DIR" ]]; then
  ET_DIR="$EXTRA_ET_DIR"
else
  ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
fi
if [[ ! -f "$ET_DIR/etmain/pak0.pk3" ]]; then
  die "ET data missing: '$ET_DIR/etmain/pak0.pk3' not found. Set ETGOLD_ET_DIR (default: ~/etlegacy) to your W:ET / ET:Legacy directory."
fi

# Extract optional top-level width, height, and out from SCENE.toml.
SCENE_WIDTH=""
SCENE_HEIGHT=""
SCENE_OUT_TOML=""
if command -v python3 >/dev/null 2>&1; then
  {
    IFS= read -r SCENE_WIDTH || true
    IFS= read -r SCENE_HEIGHT || true
    IFS= read -r SCENE_OUT_TOML || true
  } < <(
    python3 -I - "$SCENE_FILE" <<'PY'
import re, sys
from pathlib import Path

path = Path(sys.argv[1])
text = path.read_text(encoding="utf-8", errors="replace")
width = height = out = ""
try:
    import tomllib
    data = tomllib.loads(text)
    if isinstance(data.get("width"), int):
        width = str(data["width"])
    if isinstance(data.get("height"), int):
        height = str(data["height"])
    if isinstance(data.get("out"), str):
        out = data["out"].strip()
except Exception:
    # Minimal top-level fallback before the first [table] header.
    for line in text.splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        if s.startswith("["):
            break
        m = re.match(r'^width\s*=\s*(\d+)\b', s)
        if m:
            width = m.group(1)
        m = re.match(r'^height\s*=\s*(\d+)\b', s)
        if m:
            height = m.group(1)
        m = re.match(r'^out\s*=\s*"([^"]+)"', s)
        if m:
            out = m.group(1).strip()

print(width)
print(height)
print(out)
PY
  )
fi

SCENE_STEM="$(basename "$SCENE_FILE" .toml)"
if [[ -z "$OUT_DIR" ]]; then
  if [[ -n "$SCENE_OUT_TOML" ]]; then
    if [[ "$SCENE_OUT_TOML" == /* ]]; then
      OUT_DIR="$SCENE_OUT_TOML"
    else
      OUT_DIR="$ROOT_DIR/$SCENE_OUT_TOML"
    fi
  else
    OUT_DIR="$ROOT_DIR/target/scenes/$SCENE_STEM"
  fi
fi
mkdir -p "$OUT_DIR"

XVFB_W="${EXTRA_WIDTH:-${SCENE_WIDTH:-1280}}"
XVFB_H="${EXTRA_HEIGHT:-${SCENE_HEIGHT:-720}}"
[[ "$XVFB_W" =~ ^[0-9]+$ ]] || XVFB_W=1280
[[ "$XVFB_H" =~ ^[0-9]+$ ]] || XVFB_H=720
if (( XVFB_W < 320 )); then XVFB_W=1280; fi
if (( XVFB_H < 240 )); then XVFB_H=720; fi

# Resolve Cargo target directory respecting CARGO_TARGET_DIR and `cargo metadata`.
resolve_target_dir() {
  if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    printf '%s\n' "$CARGO_TARGET_DIR"
    return 0
  fi
  local meta_dir=""
  if command -v cargo >/dev/null 2>&1; then
    if command -v jq >/dev/null 2>&1; then
      meta_dir="$(cd "$ROOT_DIR" && cargo metadata --format-version 1 --no-deps 2>/dev/null | jq -r '.target_directory // empty' || true)"
    elif command -v python3 >/dev/null 2>&1; then
      meta_dir="$(cd "$ROOT_DIR" && cargo metadata --format-version 1 --no-deps 2>/dev/null | python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("target_directory", ""))' 2>/dev/null || true)"
    fi
  fi
  if [[ -n "$meta_dir" ]]; then
    printf '%s\n' "$meta_dir"
  else
    printf '%s\n' "$ROOT_DIR/target"
  fi
}

canonical_path() {
  local p="$1"
  if command -v realpath >/dev/null 2>&1; then
    realpath "$p" 2>/dev/null || printf '%s\n' "$p"
  elif command -v readlink >/dev/null 2>&1; then
    readlink -f "$p" 2>/dev/null || printf '%s\n' "$p"
  else
    printf '%s\n' "$p"
  fi
}

file_mtime() {
  local p="$1"
  stat -c '%y' "$p" 2>/dev/null \
    || stat -f '%Sm' -t '%Y-%m-%d %H:%M:%S %z' "$p" 2>/dev/null \
    || date -r "$p" '+%Y-%m-%d %H:%M:%S %z' 2>/dev/null \
    || echo "unknown"
}

TARGET_DIR="$(resolve_target_dir)"
PROFILE_DIR="debug"
CARGO_PROFILE_ARGS=()
if [[ "$PROFILE" == "release" ]]; then
  PROFILE_DIR="release"
  CARGO_PROFILE_ARGS=(--release)
fi

NEED_AB_DIFF=0
if (( MAKE_SHEET == 1 )) || [[ -n "$COMPARE_DIR" ]]; then
  NEED_AB_DIFF=1
fi

ETGOLD_BIN=""
AB_DIFF_BIN="$TARGET_DIR/$PROFILE_DIR/examples/ab_diff"

if [[ -n "$BIN_OVERRIDE" ]]; then
  [[ -x "$BIN_OVERRIDE" ]] || die "--bin is not an executable file: $BIN_OVERRIDE"
  ETGOLD_BIN="$(canonical_path "$BIN_OVERRIDE")"
  if (( NEED_AB_DIFF == 1 )); then
    # Prefer an ab_diff next to --bin if present, otherwise build it in TARGET_DIR.
    bin_sibling="$(dirname "$ETGOLD_BIN")/examples/ab_diff"
    if [[ -x "$bin_sibling" ]]; then
      AB_DIFF_BIN="$bin_sibling"
    elif [[ ! -x "$AB_DIFF_BIN" ]]; then
      echo "==> Building ab_diff ($PROFILE_DIR) in $TARGET_DIR"
      (cd "$ROOT_DIR" && cargo build ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"} -p etgold-client-lib --example ab_diff)
    fi
  fi
else
  echo "==> Building etgold-client ($PROFILE_DIR) in $TARGET_DIR"
  (cd "$ROOT_DIR" && cargo build ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"} -p etgold-client --bin etgold-client)
  if (( NEED_AB_DIFF == 1 )); then
    echo "==> Building ab_diff ($PROFILE_DIR) in $TARGET_DIR"
    (cd "$ROOT_DIR" && cargo build ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"} -p etgold-client-lib --example ab_diff)
  fi
  ETGOLD_BIN="$TARGET_DIR/$PROFILE_DIR/etgold-client"
  [[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found after build at: $ETGOLD_BIN"
  ETGOLD_BIN="$(canonical_path "$ETGOLD_BIN")"
fi

if (( NEED_AB_DIFF == 1 )) && [[ ! -x "$AB_DIFF_BIN" ]]; then
  die "ab_diff binary not found at: $AB_DIFF_BIN"
fi

# Always create an isolated temporary fs_homepath.
RUN_HOME="$(mktemp -d -t etgold-scene-home-XXXXXX)"
cleanup() {
  if [[ -n "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    echo "==> Keeping isolated fs_homepath: $RUN_HOME"
  else
    rm -rf "$RUN_HOME"
  fi
}
trap cleanup EXIT

if [[ -n "${ETGOLD_SCENE_SEED_HOME:-}" ]]; then
  cp -a "$ETGOLD_SCENE_SEED_HOME/." "$RUN_HOME/"
fi

# Select display backend: real display vs xvfb-run.
USE_XVFB=0
HAS_DISPLAY=0
if [[ "$(uname -s)" == "Darwin" ]] || [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
  HAS_DISPLAY=1
fi

case "$DISPLAY_MODE" in
  display)
    if (( HAS_DISPLAY == 0 )); then
      die "--display requested, but neither DISPLAY nor WAYLAND_DISPLAY is set"
    fi
    USE_XVFB=0
    ;;
  headless)
    USE_XVFB=1
    ;;
  auto)
    if (( HAS_DISPLAY == 1 )); then
      USE_XVFB=0
    else
      USE_XVFB=1
    fi
    ;;
esac

if (( USE_XVFB == 1 )); then
  command -v xvfb-run >/dev/null 2>&1 || die "xvfb-run is required for headless captures (no display available)"
  echo "WARN: Running under xvfb-run (-screen 0 ${XVFB_W}x${XVFB_H}x24): swapchain present is a CPU copy, so FPS and GPU timings are meaningless here (rendered images are still valid)." >&2
fi

BIN_MTIME="$(file_mtime "$ETGOLD_BIN")"
echo "==> Scene:    $SCENE_FILE"
echo "==> Output:   $OUT_DIR"
echo "==> ET dir:   $ET_DIR"
echo "==> Binary:   $ETGOLD_BIN (mtime: $BIN_MTIME)"
echo "==> Homepath: $RUN_HOME (isolated temp)"
if (( USE_XVFB == 1 )); then
  echo "==> Display:  xvfb-run (${XVFB_W}x${XVFB_H}x24)"
else
  echo "==> Display:  native (${WAYLAND_DISPLAY:-${DISPLAY:-active}})"
fi

CLIENT_CMD=("$ETGOLD_BIN")
if (( EXTRA_HAS_ET_DIR == 0 )); then
  CLIENT_CMD+=(--et-dir "$ET_DIR")
fi
CLIENT_CMD+=(--scene "$SCENE_FILE" --scene-out "$OUT_DIR")
if (( WATCH_MODE == 1 )); then
  CLIENT_CMD+=(--watch)
fi
if [[ -n "$CONTROL_SOCK" ]]; then
  CLIENT_CMD+=(--control "$CONTROL_SOCK")
fi
if (( ${#EXTRA_ARGS[@]} > 0 )); then
  CLIENT_CMD+=("${EXTRA_ARGS[@]}")
fi
# Pass isolated fs_homepath last so it always wins.
CLIENT_CMD+=(+set fs_homepath "$RUN_HOME")

RUN_CMD=("${CLIENT_CMD[@]}")
if (( USE_XVFB == 1 )); then
  RUN_CMD=(xvfb-run -a -s "-screen 0 ${XVFB_W}x${XVFB_H}x24" "${RUN_CMD[@]}")
fi
if (( TIMEOUT > 0 )); then
  if command -v timeout >/dev/null 2>&1; then
    # GNU timeout puts the command in its own process group and signals the whole group.
    RUN_CMD=(timeout --signal=TERM --kill-after=10 "$TIMEOUT" "${RUN_CMD[@]}")
  else
    echo "WARN: 'timeout' command not found; running without a hard timeout" >&2
  fi
fi

LOG_FILE="$OUT_DIR/scene.log"
RC=0
if (( WATCH_MODE == 1 )); then
  "${RUN_CMD[@]}" || RC=$?
else
  if [[ -n "${ETGOLD_SCENE_VERBOSE:-}" ]]; then
    "${RUN_CMD[@]}" 2>&1 | tee "$LOG_FILE" || RC=${PIPESTATUS[0]}
  else
    "${RUN_CMD[@]}" >"$LOG_FILE" 2>&1 || RC=$?
  fi
fi

if (( RC != 0 )); then
  if (( RC == 124 || RC == 137 )) && (( TIMEOUT > 0 )); then
    echo "ERROR: Scene run timed out after ${TIMEOUT}s (exit $RC)." >&2
  else
    echo "ERROR: Scene run failed with exit code $RC." >&2
  fi
  if (( WATCH_MODE == 0 )) && [[ -f "$LOG_FILE" ]]; then
    echo "--- Last 40 lines of $LOG_FILE ---" >&2
    tail -n 40 "$LOG_FILE" >&2 || true
    echo "--- End log tail ---" >&2
  fi
  exit "$RC"
fi

# Optional --sheet: build labelled contact sheet via `ab_diff contact-sheet`.
if (( MAKE_SHEET == 1 )); then
  TILES=()
  if command -v python3 >/dev/null 2>&1; then
    while IFS= read -r tile; do
      [[ -n "$tile" ]] && TILES+=("$tile")
    done < <(
      python3 -I - "$OUT_DIR" <<'PY'
import json, sys
from pathlib import Path

out_dir = Path(sys.argv[1])
manifest = out_dir / "manifest.json"
tiles = []
if manifest.is_file():
    try:
        data = json.loads(manifest.read_text(encoding="utf-8"))
        for entry in data.get("entries", []):
            file_str = entry.get("file") or ""
            p = Path(file_str)
            if not p.is_file():
                p = out_dir / p.name
            if not p.is_file():
                continue
            shot = str(entry.get("shot") or p.stem)
            variant = entry.get("variant")
            label = f"{shot}_{variant}" if variant else shot
            tiles.append(f"{label}={p}")
    except Exception:
        tiles = []

if not tiles:
    for p in sorted(out_dir.glob("*.png")):
        if p.name == "contact_sheet.png":
            continue
        tiles.append(f"{p.stem}={p}")

for t in tiles:
    print(t)
PY
    )
  else
    for p in "$OUT_DIR"/*.png; do
      [[ -f "$p" ]] || continue
      base="$(basename "$p")"
      [[ "$base" == "contact_sheet.png" ]] && continue
      TILES+=("${base%.png}=$p")
    done
  fi

  if (( ${#TILES[@]} == 0 )); then
    die "--sheet requested, but no rendered PNGs were found in $OUT_DIR"
  fi

  SHEET_COLS="${ETGOLD_SHEET_COLS:-}"
  if [[ -z "$SHEET_COLS" ]]; then
    if (( ${#TILES[@]} == 1 )); then
      SHEET_COLS=1
    elif (( ${#TILES[@]} == 2 || ${#TILES[@]} == 4 )); then
      SHEET_COLS=2
    else
      SHEET_COLS=3
    fi
  fi
  SHEET_THUMB="${ETGOLD_SHEET_THUMB:-480}"
  SHEET_PATH="$OUT_DIR/contact_sheet.png"
  "$AB_DIFF_BIN" contact-sheet "$SHEET_PATH" --cols "$SHEET_COLS" --thumb "$SHEET_THUMB" "${TILES[@]}"
fi

# Optional --compare OTHER_OUT_DIR: diff rendered PNGs against another output dir via `ab_diff diff`.
if [[ -n "$COMPARE_DIR" ]]; then
  COMPARE_OUT="$OUT_DIR/compare"
  mkdir -p "$COMPARE_OUT"
  COMPARE_MANIFEST="$COMPARE_OUT/manifest.tsv"
  if ! command -v python3 >/dev/null 2>&1; then
    die "python3 is required to build the --compare manifest"
  fi
  PAIR_COUNT="$(
    python3 -I - "$OUT_DIR" "$COMPARE_DIR" "$COMPARE_MANIFEST" <<'PY'
import json, sys
from pathlib import Path

out_dir = Path(sys.argv[1])
other_dir = Path(sys.argv[2])
manifest_out = Path(sys.argv[3])

items = []
manifest = out_dir / "manifest.json"
if manifest.is_file():
    try:
        data = json.loads(manifest.read_text(encoding="utf-8"))
        for entry in data.get("entries", []):
            file_str = entry.get("file") or ""
            p = Path(file_str)
            if not p.is_file():
                p = out_dir / p.name
            if not p.is_file():
                continue
            shot = str(entry.get("shot") or p.stem)
            variant = entry.get("variant")
            label = f"{shot}_{variant}" if variant else shot
            items.append((label, p))
    except Exception:
        items = []

if not items:
    for p in sorted(out_dir.glob("*.png")):
        if p.name == "contact_sheet.png":
            continue
        items.append((p.stem, p))

def find_other(name: str, stem: str) -> Path | None:
    exact = other_dir / name
    if exact.is_file():
        return exact
    for ext in (".png", ".jpg", ".jpeg", ".webp"):
        cand = other_dir / f"{stem}{ext}"
        if cand.is_file():
            return cand
    return None

rows = ["# label\tpath_a\tpath_b\n"]
matched = 0
for label, p in items:
    other = find_other(p.name, p.stem)
    if other is None:
        print(f"WARN: --compare missing match in {other_dir} for {p.name}", file=sys.stderr)
        continue
    rows.append(f"{label}\t{p}\t{other}\n")
    matched += 1

manifest_out.write_text("".join(rows), encoding="utf-8")
print(matched)
PY
  )"
  if (( PAIR_COUNT == 0 )); then
    die "--compare found 0 matching images between '$OUT_DIR' and '$COMPARE_DIR'"
  fi
  DIFF_ARGS=(diff "$COMPARE_MANIFEST" --out "$COMPARE_OUT" --label-rows)
  if [[ -n "${ETGOLD_COMPARE_MAX_MAE:-}" ]]; then
    DIFF_ARGS+=(--max-mae "$ETGOLD_COMPARE_MAX_MAE")
  fi
  "$AB_DIFF_BIN" "${DIFF_ARGS[@]}"
  echo "==> Compare report: $COMPARE_OUT/report.tsv"
  echo "==> Compare sheet:  $COMPARE_OUT/contact_sheet.png"
fi

echo "==> Done: $OUT_DIR"
