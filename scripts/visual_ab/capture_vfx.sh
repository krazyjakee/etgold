#!/usr/bin/env bash
# Combat VFX visual sign-off (#267 bullet marks, #268 smoke): live gameplay captures that the
# still-view A/B suites can't produce.
#
# 1. Starts a local ephemeral `etlded.x86_64` (`devmap`, so `setviewpos` works; no bots) with an
#    isolated temp server homepath.
# 2. Launches the real `etgold-client` with an isolated temp `fs_homepath`, joins Allies as a
#    Covert Ops, teleports to a fixed spot (`setviewpos`), and from fixed views:
#      - fires six pistol shots at a flat wall 72 units ahead (bullet holes at close range);
#      - looks straight down and fires six shots into the floor;
#      - turns to open ground, throws a Covert Ops smoke grenade and captures the cloud while
#        it grows and lingers.
#    Every capture is an in-game `screenshotPNG`, driven by a frame-paced (`com_maxfps`) cfg.
# 3. Copies the shots out, asserts they are non-blank and that the marks / smoke changed the
#    view, and builds a contact sheet. Look at the shots: this is a visual sign-off.
#
# MANUAL / GPU-REQUIRED: needs a display and a Vulkan / OpenGL GPU; not for CI. Every run uses
# isolated temporary homepaths (never ~/.etgold).
#
# Usage: scripts/visual_ab/capture_vfx.sh [OUT_DIR]
# Env:   ETGOLD_ET_DIR (default ~/etlegacy), ETGOLD_ETLDED, ETGOLD_VFX_MOD (default legacy),
#        ETGOLD_VFX_MAP (default oasis), ETGOLD_VFX_POS ("x y z" for setviewpos),
#        ETGOLD_VFX_WALL_YAW / ETGOLD_VFX_SMOKE_YAW (default 0 / 140 for the oasis spot),
#        ETGOLD_VFX_LOAD_FRAMES (frames waited for the connect / map load, default 900 at
#        60 fps), ETGOLD_VFX_SPAWN_FRAMES (frames waited for the warmup restart and the first
#        spawn wave, default 3000), ETGOLD_VFX_PRESET (default enhanced),
#        ETGOLD_AB_CARGO_PROFILE (default --release; --profile=dev is much faster to build),
#        ETGOLD_AB_WIDTH/HEIGHT (default 1280x720), ETGOLD_VFX_TIMEOUT (seconds, default 360),
#        ETGOLD_VFX_MIN_MARK_CELLS (default 8), ETGOLD_VFX_SKIP_BUILD=1 (reuse the built
#        binaries), ETGOLD_KEEP_HOMEPATH=1.
#
# Output: $OUT/shots/{00_wall_before,01_wall_marks,02_floor_before,03_floor_marks,
#         04_smoke_weapon,05_smoke_early,06_smoke_full,07_smoke_late}.png,
#         $OUT/contact_sheet.png, $OUT/logs/.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_VFX_MOD:-legacy}"
MAP="${ETGOLD_VFX_MAP:-oasis}"
# Teleport spot: on oasis it stands on the ground 72 units from a flat wall at WALL_YAW, with
# open ground towards SMOKE_YAW (probed against the BSP brushes).
read -r X Y Z <<<"${ETGOLD_VFX_POS:-9361 4133 -440}"
WALL_YAW="${ETGOLD_VFX_WALL_YAW:-0}"
SMOKE_YAW="${ETGOLD_VFX_SMOKE_YAW:-140}"
LOAD_FRAMES="${ETGOLD_VFX_LOAD_FRAMES:-900}"
# The Legacy public config adds a 30 s warmup; the player spawns on the first wave after it.
SPAWN_FRAMES="${ETGOLD_VFX_SPAWN_FRAMES:-3000}"
PRESET="${ETGOLD_VFX_PRESET:-enhanced}"
OUT="${1:-$ROOT_DIR/target/vfx-capture}"
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"
WIDTH="${ETGOLD_AB_WIDTH:-1280}"
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
TIMEOUT="${ETGOLD_VFX_TIMEOUT:-360}"
SHOTS="00_wall_before 01_wall_marks 02_floor_before 03_floor_marks 04_smoke_weapon 05_smoke_early 06_smoke_full 07_smoke_late"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ -x "$ETLDED" ]] || die "etlded binary not found at $ETLDED (set ETGOLD_ET_DIR / ETGOLD_ETLDED)"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: ETGold renders on a GPU"

PORT="${ETGOLD_PORT:-$(python3 -I -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')}"
SERVER_HOME="$(mktemp -d -t etgold-vfx-server-XXXXXX)"
CLIENT_HOME="$(mktemp -d -t etgold-vfx-client-XXXXXX)"
SERVER_PID=""
cleanup() {
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" ]]; then
    rm -rf "$SERVER_HOME" "$CLIENT_HOME"
  fi
}
trap cleanup EXIT

mkdir -p "$OUT/shots" "$OUT/logs" "$CLIENT_HOME/$MOD"
rm -f "$OUT"/shots/*.png
cd "$ROOT_DIR"

[[ -n "${ETGOLD_VFX_SKIP_BUILD:-}" ]] ||
  cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client --example ab_diff
PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF="$BIN_DIR/examples/ab_diff"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF" ]] || die "ab_diff binary not found at $AB_DIFF"

# 1. Local devmap server (cheats on for `setviewpos`), no bots.
SERVER_LOG="$OUT/logs/etlded.log"
ETGOLD_ET_DIR="$ET_DIR" ETGOLD_ETLDED="$ETLDED" ETGOLD_MOD="$MOD" ETGOLD_MAP="$MAP" \
ETGOLD_MAP_CMD=devmap ETGOLD_PORT="$PORT" ETGOLD_HOMEPATH="$SERVER_HOME" ETGOLD_GAMETYPE=2 \
ETGOLD_EXTRA_ARGS="+set timelimit 30 +set omnibot_enable 0" \
  "$ROOT_DIR/scripts/etlded/run_test_server.sh" >"$SERVER_LOG" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 60); do
  kill -0 "$SERVER_PID" 2>/dev/null || die "etlded exited prematurely (see $SERVER_LOG)"
  grep -qE "InitGame|Opening IP socket" "$SERVER_LOG" 2>/dev/null && break
  sleep 0.5
done
grep -qE "InitGame|Opening IP socket" "$SERVER_LOG" || die "etlded never became ready ($SERVER_LOG)"
sleep 1

# Single pistol shots (no overheat, no spread at rest), one per view angle: each shot re-aims
# with `setviewpos x y z pitch yaw roll 0` (teleports never add velocity) so the holes land
# side by side instead of on top of each other.
shots() { # shots "<pitch> <yaw>"...
  local aim
  for aim in "$@"; do
    printf 'setviewpos %s %s %s %s 0 0\nwait 30\n+attack\nwait 3\n-attack\nwait 6\n' \
      "$X" "$Y" "$Z" "$aim"
  done
}
view() { # view <pitch> <yaw>
  printf 'setviewpos %s %s %s %s %s 0 0\nwait 40\n' "$X" "$Y" "$Z" "$1" "$2"
}
W=$WALL_YAW
WALL_SHOTS=$(shots "0 $W" "-4 $((W - 5))" "4 $((W + 5))" "-4 $((W + 5))" "4 $((W - 5))" "0 $((W + 9))")
FLOOR_SHOTS=$(shots "89 0" "84 0" "84 90" "84 180" "84 270" "80 45")

# 2. Frame-paced session (com_maxfps 60 focused and unfocused: `wait 60` ~ 1 s).
cat >"$CLIENT_HOME/$MOD/vfx_session.cfg" <<EOF
// Combat VFX capture sequence (#267 / #268)
wait $LOAD_FRAMES
team b
wait 30
class c
wait $SPAWN_FRAMES
weaponbank 2
$(view 0 "$WALL_YAW")
wait 80
screenshotPNG 00_wall_before
wait 10
$WALL_SHOTS
$(view 0 "$WALL_YAW")
screenshotPNG 01_wall_marks
wait 10
$(view 89 "$WALL_YAW")
screenshotPNG 02_floor_before
wait 10
$FLOOR_SHOTS
$(view 89 "$WALL_YAW")
screenshotPNG 03_floor_marks
wait 10
$(view 0 "$SMOKE_YAW")
weaponbank 5
wait 90
screenshotPNG 04_smoke_weapon
+attack
wait 15
-attack
wait 120
screenshotPNG 05_smoke_early
wait 240
screenshotPNG 06_smoke_full
wait 420
screenshotPNG 07_smoke_late
wait 20
quit
EOF

LOG="$OUT/logs/client.log"
echo "==> etgold-client: $MAP @ setviewpos $X $Y $Z ($PRESET)"
timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" --et-dir "$ET_DIR" \
  --preset "$PRESET" --width "$WIDTH" --height "$HEIGHT" \
  +set fs_homepath "$CLIENT_HOME" +set fs_game "$MOD" +set cl_profile vfx_capture \
  +set name ETGold_VFX +set cl_allowDownload 0 +set s_volume 0 \
  +set com_maxfps 60 +set com_maxfpsUnfocused 0 \
  +set cg_draw2D 0 +set cg_drawGun 1 +set cg_drawCrosshair 0 +set cg_fov 90 \
  +set con_notifytime 0 +set con_numNotifies 0 \
  +connect "127.0.0.1:$PORT" +exec vfx_session.cfg >"$LOG" 2>&1 || true
grep -q "gamestate received" "$LOG" || die "client never received a gamestate (see $LOG)"

# 3. Collect, check and summarise.
TILES=()
FAILURES=0
for name in $SHOTS; do
  src="$(find "$CLIENT_HOME" -name "$name.png" -print -quit)"
  if [[ -z "$src" ]]; then
    echo "FAIL: no $name.png (see $LOG)" >&2
    FAILURES=$((FAILURES + 1))
    continue
  fi
  cp "$src" "$OUT/shots/$name.png"
  "$AB_DIFF" assert-not-blank "$OUT/shots/$name.png" --max-clear-frac 0.90 >>"$LOG" 2>&1 \
    || { echo "WARN: $name.png looks blank" >&2; FAILURES=$((FAILURES + 1)); }
  TILES+=("$name=$OUT/shots/$name.png")
done
if ((${#TILES[@]} > 0)); then
  "$AB_DIFF" contact-sheet "$OUT/contact_sheet.png" --cols 4 --thumb 640 "${TILES[@]}"
fi
# The smoke must change the scene; each shot aimed at the wall / floor must leave a mark. Marks
# are tiny, so they are counted as changed blobs in the aimed-at centre box (PIL) rather than
# by whole-frame MAE, which swaying foliage and the viewmodel dominate.
if [[ -s "$OUT/shots/04_smoke_weapon.png" && -s "$OUT/shots/06_smoke_full.png" ]]; then
  "$AB_DIFF" assert-diff "$OUT/shots/04_smoke_weapon.png" "$OUT/shots/06_smoke_full.png" \
    --min-mae 2.0 || { echo "FAIL: the smoke cloud did not change the view" >&2; FAILURES=$((FAILURES + 1)); }
fi
count_marks() { # count_marks <before> <after> -> changed 16x16 cells in the centre box
  python3 -I - "$OUT/shots/$1.png" "$OUT/shots/$2.png" <<'PYEOF'
import sys
from PIL import Image, ImageChops
a, b = (Image.open(p).convert("L") for p in sys.argv[1:3])
w, h = a.size
box = (w * 3 // 8, h * 2 // 8, w * 5 // 8, h * 6 // 8)
d = ImageChops.difference(a.crop(box), b.crop(box)).point(lambda v: 255 if v > 24 else 0)
cells = sum(
    1
    for y in range(0, d.size[1], 16)
    for x in range(0, d.size[0], 16)
    if d.crop((x, y, x + 16, y + 16)).getbbox()
)
print(cells)
PYEOF
}
MIN_MARK_CELLS="${ETGOLD_VFX_MIN_MARK_CELLS:-8}"
for pair in "00_wall_before 01_wall_marks wall" "02_floor_before 03_floor_marks floor"; do
  read -r before after what <<<"$pair"
  [[ -s "$OUT/shots/$before.png" && -s "$OUT/shots/$after.png" ]] || continue
  if cells="$(count_marks "$before" "$after" 2>/dev/null)"; then
    echo "$what: $cells changed 16px cells around the aim point (6 shots fired)"
    ((cells >= MIN_MARK_CELLS)) \
      || { echo "FAIL: $what shows $cells < $MIN_MARK_CELLS marked cells" >&2; FAILURES=$((FAILURES + 1)); }
  else
    echo "WARN: python3 + PIL unavailable, $what marks not counted (check the shots)" >&2
  fi
done
if grep -inE "panicked at|Failed to compile shader|wgpu.*error" "$LOG" >&2; then
  FAILURES=$((FAILURES + 1))
fi
echo "Shots: $OUT/shots ; contact sheet: $OUT/contact_sheet.png"
((FAILURES == 0)) || die "$FAILURES problem(s) (see $OUT/logs)"
