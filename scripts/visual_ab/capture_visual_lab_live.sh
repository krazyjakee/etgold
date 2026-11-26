#!/usr/bin/env bash
# Visual Lab live-gameplay on/off sign-off (#189, #191, #200, #201): the effects the still-view
# matrix (`capture_visual_lab.sh`) can't show because they need player models, live fire,
# smoke / explosions or a view toward the sun.
#
# 1. Starts a local ephemeral `etlded.x86_64` (`devmap`: cheats for `setviewpos`, `noclip`,
#    `cg_thirdPerson`; no bots) with an isolated server homepath.
# 2. Launches the real `etgold-client` (Enhanced preset, `r_expEnabled 1`, every feature `0`)
#    with an isolated `fs_homepath`, joins Allies and plays a frame-paced (`com_maxfps 60`) cfg.
#    Every Visual Lab cvar applies live, so each pair is taken in the same session from the same
#    `setviewpos` view a few frames apart (`<scene>_off.png` / `<scene>_on.png`); every shot
#    re-teleports to its view first (no drift on dunes; mid-air views stay put). The player is
#    a Soldier (flamethrower + Colt), then a Covert Ops for the smoke scene:
#      lightgrid  #189 `r_expDirLightgrid`: own player model in third person (`cg_thirdPerson`)
#                 in the sun and in the shade, from behind / the side / the front.
#      debris     #200 `r_expCombatDebris`: pistol shots at a wall (impact chips in flight), the
#                 floor where the brass landed (it must rest there, not sink) and a frame series
#                 of one casing's flight (`brass_<state>_<NN>.png`).
#      flame      #191 `r_expDynamicShadows` (+ `r_expLightFlicker` frame series): flamethrower
#                 fired at a wall in the shade, first and third person.
#      grenade    #200 `r_expSoftParticles` + #191 `r_expDynamicShadows`: three identical grenade
#                 throws at the wall's foot (all off / soft particles / dynamic shadows), each a
#                 frame series through the explosion seen from mid-air (`grenade_<state>_<NN>`).
#      smoke      #200 `r_expSoftParticles`: two identical Covert Ops smoke grenades against the
#                 wall seen from mid-air (off, then on: the soft variant is chosen when the plume
#                 spawns).
#      sky        #201 `r_expSkyAtmosphere`: noclip views toward the `q3map_sun` direction, the
#                 horizon under the sun, away from it and to the side, then from the ground.
# 3. Builds per-scene contact sheets (`report/<scene>/contact_sheet.png`, rows: on | off | 4x
#    diff heatmap, from `ab_diff diff`), frame-series sheets for the grenade / smoke / flicker
#    runs, and `summary.tsv` (MAE per pair). Look at every sheet: this is a visual sign-off.
#
# MANUAL / GPU-REQUIRED: needs a display and a Vulkan / OpenGL GPU; not for CI. Every run uses
# isolated temporary homepaths (never ~/.etgold).
#
# Usage: scripts/visual_ab/capture_visual_lab_live.sh [OUT_DIR]
# Env:   ETGOLD_ET_DIR (default ~/etlegacy), ETGOLD_ETLDED, ETGOLD_VLL_MOD (default legacy),
#        ETGOLD_VLL_MAP (oasis | battery; battery only has a sky spot), ETGOLD_VLL_SCENES
#        (default "lightgrid debris grenade flame smoke sky" on oasis, "sky" on battery),
#        ETGOLD_VLL_SUN_POS / _SHADE_POS / _WALL_POS / _SKY_POS ("x y z"), ETGOLD_VLL_SUN_YAW /
#        _SHADE_YAW / _WALL_YAW, ETGOLD_VLL_SKY_SUN ("pitch yaw" toward q3map_sun),
#        ETGOLD_VLL_LOAD_FRAMES (default 900), ETGOLD_VLL_SPAWN_FRAMES (default 1800: the Legacy
#        config still runs a 30 s warmup whose restart respawns the player),
#        ETGOLD_VLL_RESPAWN_FRAMES (default 1900: the class switch waits for a reinforcement wave),
#        ETGOLD_AB_CARGO_PROFILE (default --release; --profile=dev builds much faster),
#        ETGOLD_AB_WIDTH/HEIGHT (default 1280x720), ETGOLD_VLL_TIMEOUT (seconds, default 900),
#        ETGOLD_VLL_SKIP_BUILD=1 (reuse the built binaries), ETGOLD_KEEP_HOMEPATH=1.
#
# Output: $OUT/shots/*.png, $OUT/report/<scene>/contact_sheet.png, $OUT/report/*_series.png,
#         $OUT/summary.tsv, $OUT/logs/.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_VLL_MOD:-legacy}"
MAP="${ETGOLD_VLL_MAP:-oasis}"
OUT="${1:-$ROOT_DIR/target/visual-lab-live}"
CARGO_PROFILE="${ETGOLD_AB_CARGO_PROFILE:---release}"
WIDTH="${ETGOLD_AB_WIDTH:-1280}"
HEIGHT="${ETGOLD_AB_HEIGHT:-720}"
TIMEOUT="${ETGOLD_VLL_TIMEOUT:-900}"
LOAD_FRAMES="${ETGOLD_VLL_LOAD_FRAMES:-900}"
SPAWN_FRAMES="${ETGOLD_VLL_SPAWN_FRAMES:-1800}"
RESPAWN_FRAMES="${ETGOLD_VLL_RESPAWN_FRAMES:-1900}"

# Per-map spots (ET coordinates; probed against the stock BSPs: spawn points the lightgrid marks
# as sunlit (directed light) / shaded (ambient only), a flat wall 72u ahead with open ground
# behind, and a mid-air noclip spot under the sky. Sun angles from the sky shader's q3map_sun:
# oasis `sd_siwasky` = yaw 199 elevation 49, battery `sd_batterysky` = yaw 140 elevation 8.
case "$MAP" in
  oasis)
    DEF_SCENES="lightgrid debris grenade flame smoke sky"
    DEF_SUN_POS="832 2664 -466"; DEF_SUN_YAW=199
    DEF_SHADE_POS="7472 4164 -164"; DEF_SHADE_YAW=0
    DEF_WALL_POS="9361 4133 -440"; DEF_WALL_YAW=0
    DEF_SKY_POS="5000 4500 900"; DEF_SKY_SUN="-49 199"
    ;;
  battery)
    DEF_SCENES="sky"
    DEF_SUN_POS=""; DEF_SUN_YAW=0; DEF_SHADE_POS=""; DEF_SHADE_YAW=0
    DEF_WALL_POS=""; DEF_WALL_YAW=0
    DEF_SKY_POS="3000 -2000 900"; DEF_SKY_SUN="-8 140"
    ;;
  *)
    DEF_SCENES=""; DEF_SUN_POS=""; DEF_SUN_YAW=0; DEF_SHADE_POS=""; DEF_SHADE_YAW=0
    DEF_WALL_POS=""; DEF_WALL_YAW=0; DEF_SKY_POS=""; DEF_SKY_SUN="-45 0"
    ;;
esac
SCENES=" ${ETGOLD_VLL_SCENES:-$DEF_SCENES} "
SUN_POS="${ETGOLD_VLL_SUN_POS:-$DEF_SUN_POS}"; SUN_YAW="${ETGOLD_VLL_SUN_YAW:-$DEF_SUN_YAW}"
SHADE_POS="${ETGOLD_VLL_SHADE_POS:-$DEF_SHADE_POS}"; SHADE_YAW="${ETGOLD_VLL_SHADE_YAW:-$DEF_SHADE_YAW}"
WALL_POS="${ETGOLD_VLL_WALL_POS:-$DEF_WALL_POS}"; WALL_YAW="${ETGOLD_VLL_WALL_YAW:-$DEF_WALL_YAW}"
SKY_POS="${ETGOLD_VLL_SKY_POS:-$DEF_SKY_POS}"; SKY_SUN="${ETGOLD_VLL_SKY_SUN:-$DEF_SKY_SUN}"

die() { echo "ERROR: $*" >&2; exit 1; }
[[ "$SCENES" != "  " ]] || die "no scenes for map $MAP (set ETGOLD_VLL_SCENES and the spots)"
[[ -x "$ETLDED" ]] || die "etlded binary not found at $ETLDED (set ETGOLD_ET_DIR / ETGOLD_ETLDED)"
[[ -f "$ET_DIR/etmain/pak0.pk3" ]] || die "pak0.pk3 missing under $ET_DIR/etmain"
[[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] || die "no display: ETGold renders on a GPU"
has_scene() { [[ "$SCENES" == *" $1 "* ]]; }
need_spot() { [[ -n "$2" ]] || die "scene $1 needs a spot on $MAP (see the Env list)"; }
has_scene lightgrid && { need_spot lightgrid "$SUN_POS"; need_spot lightgrid "$SHADE_POS"; }
for s in debris grenade smoke; do has_scene "$s" && need_spot "$s" "$WALL_POS"; done
has_scene flame && need_spot flame "$SHADE_POS"
has_scene sky && need_spot sky "$SKY_POS"

PORT="${ETGOLD_PORT:-$(python3 -I -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')}"
SERVER_HOME="$(mktemp -d -t etgold-vll-server-XXXXXX)"
CLIENT_HOME="$(mktemp -d -t etgold-vll-client-XXXXXX)"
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

mkdir -p "$OUT/shots" "$OUT/logs" "$OUT/report" "$CLIENT_HOME/$MOD"
rm -rf "$OUT"/shots/*.png "$OUT"/report/*
cd "$ROOT_DIR"

[[ -n "${ETGOLD_VLL_SKIP_BUILD:-}" ]] ||
  cargo build -q $CARGO_PROFILE -p etgold-client --bin etgold-client --example ab_diff
PROFILE_DIR=$([[ "$CARGO_PROFILE" == "--release" ]] && echo release || echo debug)
BIN_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/$PROFILE_DIR"
ETGOLD_BIN="$BIN_DIR/etgold-client"
AB_DIFF="$BIN_DIR/examples/ab_diff"
[[ -x "$ETGOLD_BIN" ]] || die "etgold-client binary not found at $ETGOLD_BIN"
[[ -x "$AB_DIFF" ]] || die "ab_diff binary not found at $AB_DIFF"

# 1. Local devmap server, no bots.
SERVER_LOG="$OUT/logs/etlded.log"
ETGOLD_ET_DIR="$ET_DIR" ETGOLD_ETLDED="$ETLDED" ETGOLD_MOD="$MOD" ETGOLD_MAP="$MAP" \
ETGOLD_MAP_CMD=devmap ETGOLD_PORT="$PORT" ETGOLD_HOMEPATH="$SERVER_HOME" ETGOLD_GAMETYPE=2 \
ETGOLD_EXTRA_ARGS="+set timelimit 60 +set omnibot_enable 0 +set g_doWarmup 0" \
  "$ROOT_DIR/scripts/etlded/run_test_server.sh" >"$SERVER_LOG" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 60); do
  kill -0 "$SERVER_PID" 2>/dev/null || die "etlded exited prematurely (see $SERVER_LOG)"
  grep -qE "InitGame|Opening IP socket" "$SERVER_LOG" 2>/dev/null && break
  sleep 0.5
done
grep -qE "InitGame|Opening IP socket" "$SERVER_LOG" || die "etlded never became ready ($SERVER_LOG)"
sleep 1

# 2. Session cfg helpers (`wait 60` ~ 1 s at com_maxfps 60).
EXPECTED=()   # every screenshot name the cfg takes
PAIRS=()      # "scene label" -> <label>_on / <label>_off
SERIES=()     # "sheet_name cols label..." frame-series contact sheets
CUR_VIEW=""   # last `view`: every shot re-teleports there first (teleports zero the velocity,
              # so a player on a slope or in mid-air never drifts between paired shots)
shot() {
  EXPECTED+=("$1")
  # The teleport round-trips through the server (sv_fps 20): give it ~0.2 s.
  [[ -n "$CUR_VIEW" ]] && printf 'setviewpos %s 0 1\nwait 12\n' "$CUR_VIEW"
  printf 'screenshotPNG %s\nwait 4\n' "$1"
  return 0
}
view() { # view "<x y z>" <pitch> <yaw>   (useViewHeight 1: z is the eye height)
  CUR_VIEW="$1 $2 $3"
  printf 'setviewpos %s %s %s 0 1\nwait 45\n' "$1" "$2" "$3"
}
pair() { # pair <scene> <label> <cvar>: off then on from the current view, cvar left off
  PAIRS+=("$1 $2")
  printf 'set %s 0\nwait 30\n' "$3"; shot "${2}_off"
  printf 'set %s 1\nwait 30\n' "$3"; shot "${2}_on"
  printf 'set %s 0\nwait 10\n' "$3"
}
respawn_as() { # respawn_as <team args...>: latch class / weapons, respawn (reinforcement wave
  # times come from the map script, up to 30 s)
  printf 'team b %s\nwait 30\nkill\nwait %s\n' "$*" "$RESPAWN_FRAMES"
}
# Spot helpers: shift "<x y z>" by (dx, dy, dz) / place at distance along a yaw.
offset() { awk -v p="$1" -v dx="$2" -v dy="$3" -v dz="$4" \
  'BEGIN { split(p, a, " "); printf "%d %d %d", a[1] + dx, a[2] + dy, a[3] + dz }'; }
along() { # along "<x y z>" <yaw> <dist> [dz]
  awk -v p="$1" -v yaw="$2" -v d="$3" -v dz="${4:-0}" 'BEGIN { split(p, a, " ");
    r = yaw * 3.14159265 / 180; printf "%d %d %d", a[1] + d * cos(r), a[2] + d * sin(r), a[3] + dz }'; }
eye() { offset "$1" 0 0 56; }  # spawn / floor origin -> standing eye height
state_bit() { [[ "$1" == "$2" ]] && echo 1 || echo 0; }

SESSION="$CLIENT_HOME/$MOD/vll_session.cfg"
{
  echo "// Visual Lab live sign-off (#189 #191 #200 #201) on $MAP"
  echo "wait $LOAD_FRAMES"
  # Soldier with flamethrower + Colt (pistol brass, grenades in bank 4). No `noclip` (it stops
  # the weapons firing and hides the own body in third person); shots re-teleport instead.
  echo "team b 0 6 7"
  echo "wait $SPAWN_FRAMES"
  echo "set cg_thirdPersonRange 110"

  if has_scene lightgrid; then
    # #189: own body in third person; yaw toward the sun, so angle 0 shows the shaded back,
    # 180 the sunlit front and 90 the side.
    echo "set cg_thirdPerson 1"
    for spot in "sun:$SUN_POS:$SUN_YAW" "shade:$SHADE_POS:$SHADE_YAW"; do
      IFS=: read -r name pos yaw <<<"$spot"
      view "$(eye "$pos")" 12 "$yaw"
      for angle in 0 90 180; do
        echo "set cg_thirdPersonAngle $angle"
        echo "wait 30"
        pair lightgrid "lightgrid_${name}_a${angle}" r_expDirLightgrid
      done
    done
    echo "set cg_thirdPersonAngle 0"
    echo "set cg_thirdPerson 0"
    echo "wait 20"
  fi

  if has_scene debris; then
    # #200: 6 pistol shots at the wall and a shot while the chips fly; then the brass on the
    # floor (ejected to the right) after 1 s, and after 3 s from above in third person (it
    # must rest there, not sink through the floor).
    WALL_EYE="$(eye "$WALL_POS")"
    echo "weaponbank 2"
    echo "wait 60"
    for state in off on; do
      echo "set r_expCombatDebris $(state_bit "$state" on)"
      echo "wait 10"
      for aim in "0 0" "-3 -4" "3 4" "-3 4" "3 -4" "0 6"; do
        read -r p y <<<"$aim"
        printf 'setviewpos %s %s %s 0 1\nwait 12\n+attack\nwait 2\n-attack\n' \
          "$WALL_EYE" "$p" "$((WALL_YAW + y))"
      done
      CUR_VIEW="$WALL_EYE 0 $WALL_YAW"
      shot "debris_${state}_impact"
      echo "wait 50"
      view "$WALL_EYE" 55 "$((WALL_YAW - 100))"
      shot "debris_${state}_brass1s"
      printf 'set cg_thirdPerson 1\nset cg_thirdPersonAngle 150\nset cg_thirdPersonRange 140\n'
      view "$WALL_EYE" 50 "$WALL_YAW"
      echo "wait 60"
      shot "debris_${state}_brass3s"
      printf 'set cg_thirdPerson 0\nset cg_thirdPersonAngle 0\nset cg_thirdPersonRange 110\n'
      # One shot fired half-turned to the right: frame series of the casing's flight + rest.
      view "$WALL_EYE" 40 "$((WALL_YAW - 95))"
      printf '+attack\nwait 2\n-attack\n'
      CUR_VIEW=""
      names=()
      for i in $(seq -w 0 7); do shot "brass_${state}_$i"; names+=("brass_${state}_$i"); echo "wait 4"; done
      SERIES+=("brass_${state}_series 4 ${names[*]}")
      echo "wait 300"
    done
    PAIRS+=("debris debris_impact" "debris debris_brass1s" "debris debris_brass3s")
    echo "set r_expCombatDebris 0"
  fi

  if has_scene flame; then
    # #191: flamethrower at a wall in the shade; dynamic shadows off/on while firing (first
    # person, and third person from the side), then a flicker frame series (only fire / torch
    # map lights flicker).
    SHADE_EYE="$(eye "$SHADE_POS")"
    echo "weaponbank 3"
    for tp in 0 1; do
      printf 'set cg_thirdPerson %d\nset cg_thirdPersonAngle %d\n' "$tp" "$((tp * 120))"
      view "$SHADE_EYE" 10 "$SHADE_YAW"
      echo "+attack"
      echo "wait 40"
      pair flame "flame_tp${tp}" r_expDynamicShadows
      echo "-attack"
      echo "wait 90"
    done
    printf 'set cg_thirdPerson 0\nset cg_thirdPersonAngle 0\n'
    for state in off on; do
      printf 'set r_expLightFlicker %d\nwait 20\n' "$(state_bit "$state" on)"
      view "$SHADE_EYE" 10 "$SHADE_YAW"
      names=()
      for i in 0 1 2 3; do shot "flicker_${state}_$i"; names+=("flicker_${state}_$i"); echo "wait 7"; done
      SERIES+=("flicker_${state}_series 4 ${names[*]}")
    done
    echo "set r_expLightFlicker 0"
  fi

  # Explosions / smoke are watched from mid-air in `noclip` (a teleport spits the player out at
  # 400 u/s, so without it the view drifts and the fall kills): 420u back from the wall, 240u
  # up, looking down at its foot. `noclip` stops weapons firing, so it is only on while
  # watching.
  air_watch() { printf 'noclip on\nwait 5\nsetviewpos %s 0 1\nwait 45\n' "$AIR_VIEW"; CUR_VIEW=""; }
  air_leave() { # back on the ground first: dropping from up there is lethal
    printf 'setviewpos %s 0 %s 0 1\nwait 30\nnoclip off\nwait 20\n' "$(eye "$WALL_POS")" "$WALL_YAW"
  }
  AIR_VIEW="$(eye "$(along "$WALL_POS" "$((WALL_YAW + 180))" 420 240)") 28 $WALL_YAW"
  if has_scene grenade; then
    # #200 soft particles / #191 explosion shadows: three identical throws at the wall's foot.
    # Frame series through the explosion (fuse ~4 s).
    WALL_EYE="$(eye "$WALL_POS")"
    # Thrown from 300u back, then watched from mid-air.
    BACK="$(eye "$(along "$WALL_POS" "$((WALL_YAW + 180))" 300)")"
    echo "weaponbank 4"
    echo "wait 60"
    for state in off soft shadows; do
      printf 'set r_expSoftParticles %d\nset r_expDynamicShadows %d\n' \
        "$(state_bit "$state" soft)" "$(state_bit "$state" shadows)"
      printf 'weaponbank 4\nwait 40\n'
      view "$BACK" -4 "$WALL_YAW"
      printf '+attack\nwait 3\n-attack\nwait 90\n'
      air_watch
      names=()
      for i in $(seq -w 0 13); do shot "grenade_${state}_$i"; names+=("grenade_${state}_$i"); echo "wait 10"; done
      air_leave
      SERIES+=("grenade_${state}_series 7 ${names[*]}")
      echo "wait 200"
    done
    printf 'set r_expSoftParticles 0\nset r_expDynamicShadows 0\n'
  fi

  if has_scene smoke; then
    # #200: Covert Ops smoke thrown at the wall's foot, watched from mid-air; off, then (after
    # the first cloud is gone) on.
    respawn_as 4
    WALL_EYE="$(eye "$WALL_POS")"
    for state in off on; do
      printf 'set r_expSoftParticles %d\nwait 10\n' "$(state_bit "$state" on)"
      echo "weaponbank 5"
      view "$WALL_EYE" 20 "$WALL_YAW"
      printf '+attack\nwait 15\n-attack\nwait 30\n'
      air_watch
      names=()
      for t in 2 5 9 14; do
        echo "wait 120"
        shot "smoke_${state}_${t}s"; names+=("smoke_${state}_${t}s")
      done
      air_leave
      SERIES+=("smoke_${state}_series 4 ${names[*]}")
      echo "wait 2400"
    done
    PAIRS+=("smoke smoke_2s" "smoke smoke_5s" "smoke smoke_9s" "smoke smoke_14s")
    echo "set r_expSoftParticles 0"
  fi

  if has_scene sky; then
    # #201: under the sky; toward the sun, the horizon below it, away from it and to the side;
    # then from the ground (sun spot) toward the sun over the dunes.
    read -r SUN_PITCH SUN_YAW_SKY <<<"$SKY_SUN"
    echo "set cg_thirdPerson 0"
    echo "noclip on"
    view "$SKY_POS" "$SUN_PITCH" "$SUN_YAW_SKY"
    pair sky sky_sun r_expSkyAtmosphere
    view "$SKY_POS" 6 "$SUN_YAW_SKY"
    pair sky sky_horizon_sun r_expSkyAtmosphere
    view "$SKY_POS" 6 "$((SUN_YAW_SKY + 180))"
    pair sky sky_horizon_away r_expSkyAtmosphere
    view "$SKY_POS" 6 "$((SUN_YAW_SKY + 90))"
    pair sky sky_horizon_side r_expSkyAtmosphere
    if [[ -n "$SUN_POS" ]]; then
      view "$(eye "$SUN_POS")" -12 "$SUN_YAW_SKY"
      pair sky sky_ground_sun r_expSkyAtmosphere
      view "$(eye "$SUN_POS")" -4 "$((SUN_YAW_SKY + 180))"
      pair sky sky_ground_away r_expSkyAtmosphere
    fi
  fi

  echo "wait 90"
  echo "quit"
} >"$SESSION"
cp "$SESSION" "$OUT/logs/vll_session.cfg"

LOG="$OUT/logs/client.log"
echo "==> etgold-client: $MAP, scenes:$SCENES"
timeout --signal=TERM --kill-after=10 "$TIMEOUT" "$ETGOLD_BIN" --et-dir "$ET_DIR" \
  --preset enhanced --width "$WIDTH" --height "$HEIGHT" \
  +set fs_homepath "$CLIENT_HOME" +set fs_game "$MOD" +set cl_profile vll_capture \
  +set name ETGold_VLL +set cl_allowDownload 0 +set s_volume 0 \
  +set com_maxfps 60 +set com_maxfpsUnfocused 0 \
  +set cg_draw2D 0 +set cg_drawGun 1 +set cg_drawCrosshair 0 +set cg_fov 90 \
  +set con_notifytime 0 +set con_numNotifies 0 \
  +set r_expEnabled 1 +set cg_brassTime 6000 \
  +connect "127.0.0.1:$PORT" +exec vll_session.cfg >"$LOG" 2>&1 || true
grep -q "gamestate received" "$LOG" || die "client never received a gamestate (see $LOG)"

# 3. Collect, check and report.
FAILURES=0
for name in "${EXPECTED[@]}"; do
  src="$(find "$CLIENT_HOME" -name "$name.png" -print -quit)"
  if [[ -z "$src" ]]; then
    echo "FAIL: no $name.png (see $LOG)" >&2
    FAILURES=$((FAILURES + 1))
    continue
  fi
  cp "$src" "$OUT/shots/$name.png"
  "$AB_DIFF" assert-not-blank "$OUT/shots/$name.png" --max-clear-frac 0.90 >>"$LOG" 2>&1 \
    || { echo "WARN: $name.png looks blank" >&2; FAILURES=$((FAILURES + 1)); }
done

: >"$OUT/manifest.tsv"
for entry in "${PAIRS[@]}"; do
  read -r scene label <<<"$entry"
  if [[ "$scene" == debris || "$scene" == smoke ]]; then
    what="${label#"${scene}"_}"
    on="$OUT/shots/${scene}_on_${what}.png"; off="$OUT/shots/${scene}_off_${what}.png"
  else
    on="$OUT/shots/${label}_on.png"; off="$OUT/shots/${label}_off.png"
  fi
  [[ -s "$on" && -s "$off" ]] || continue
  printf '%s@%s\t%s\t%s\n' "$scene" "$label" "$on" "$off" >>"$OUT/manifest.tsv"
done
if [[ -s "$OUT/manifest.tsv" ]]; then
  "$AB_DIFF" diff "$OUT/manifest.tsv" --out "$OUT/report" --thumb 426 --label-rows \
    >"$OUT/report/diff.log" || true
  for scene in lightgrid debris flame smoke sky; do
    grep -P "^\Q$scene\E@" "$OUT/manifest.tsv" >"$OUT/report/$scene.tsv" \
      || { rm -f "$OUT/report/$scene.tsv"; continue; }
    "$AB_DIFF" diff "$OUT/report/$scene.tsv" --out "$OUT/report/$scene" --thumb 426 \
      --label-rows >/dev/null || true
  done
  cut -f2,3 "$OUT/report/report.tsv" >"$OUT/summary.tsv" 2>/dev/null || true
fi
for entry in "${SERIES[@]}"; do
  read -r sheet cols names <<<"$entry"
  tiles=()
  for n in $names; do
    [[ -s "$OUT/shots/$n.png" ]] && tiles+=("$n=$OUT/shots/$n.png")
  done
  ((${#tiles[@]} > 0)) &&
    "$AB_DIFF" contact-sheet "$OUT/report/$sheet.png" --cols "$cols" --thumb 426 "${tiles[@]}"
done
if grep -inE "panicked at|Failed to compile shader|wgpu.*error" "$LOG" >&2; then
  FAILURES=$((FAILURES + 1))
fi
echo "Shots: $OUT/shots ; pair sheets: $OUT/report/<scene>/contact_sheet.png ;" \
  "series: $OUT/report/*_series.png ; MAE: $OUT/summary.tsv"
((FAILURES == 0)) || die "$FAILURES problem(s) (see $OUT/logs)"
