#!/usr/bin/env bash
# Launch a local ephemeral ET:Legacy dedicated server (etlded) for ETGold integration testing.
# Never commits or copies retail .pk3 assets into the repository; mounts user-supplied ET data read-only.
#
# The live harness (crates/etgold-cgame/tests/live_etlded.rs) drives this script with the
# server-matrix variables below; see docs/testing-live-harness.md.
set -euo pipefail

ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_MOD:-legacy}"
MAP="${ETGOLD_MAP:-oasis}"
MAP_CMD="${ETGOLD_MAP_CMD:-map}"            # map | devmap (devmap enables cheats / setviewpos)
PORT="${ETGOLD_PORT:-27969}"
SV_PURE="${ETGOLD_SV_PURE:-1}"
SV_FPS="${ETGOLD_SV_FPS:-20}"
PMOVE_FIXED="${ETGOLD_PMOVE_FIXED:-1}"
PMOVE_MSEC="${ETGOLD_PMOVE_MSEC:-8}"
GAMETYPE="${ETGOLD_GAMETYPE:-}"             # empty = mod default
RCON_PASSWORD="${ETGOLD_RCON_PASSWORD:-}"
# Extra `+set name value` style arguments, whitespace separated (no quoting support).
EXTRA_ARGS="${ETGOLD_EXTRA_ARGS:-}"
HOMEPATH="${ETGOLD_HOMEPATH:-$(mktemp -d -t etgold-etlded-XXXXXX)}"

case "$MAP_CMD" in
  map|devmap) ;;
  *) echo "ERROR: ETGOLD_MAP_CMD must be 'map' or 'devmap' (got '$MAP_CMD')" >&2; exit 1 ;;
esac

if [[ ! -x "$ETLDED" ]]; then
  echo "ERROR: etlded binary not found or not executable at: $ETLDED" >&2
  echo "Set ETGOLD_ET_DIR or ETGOLD_ETLDED to your local ET:Legacy installation." >&2
  exit 1
fi

if [[ ! -f "$ET_DIR/etmain/pak0.pk3" ]]; then
  echo "ERROR: pak0.pk3 not found under $ET_DIR/etmain" >&2
  exit 1
fi

ARGS=(
  +set dedicated 1
  +set net_ip 127.0.0.1
  +set net_port "$PORT"
  +set fs_basepath "$ET_DIR"
  +set fs_homepath "$HOMEPATH"
  +set fs_game "$MOD"
  +set sv_pure "$SV_PURE"
  +set sv_fps "$SV_FPS"
  +set sv_maxclients 16
  +set pmove_fixed "$PMOVE_FIXED"
  +set pmove_msec "$PMOVE_MSEC"
  +set g_warmup 0
  +set sv_lanForceRate 1
  +set com_hunkMegs 128
)
if [[ -n "$GAMETYPE" ]]; then
  ARGS+=(+set g_gametype "$GAMETYPE")
fi
if [[ -n "$RCON_PASSWORD" ]]; then
  ARGS+=(+set rconpassword "$RCON_PASSWORD")
fi
if [[ -n "$EXTRA_ARGS" ]]; then
  # shellcheck disable=SC2206 # intentional word splitting
  ARGS+=($EXTRA_ARGS)
fi
ARGS+=(+"$MAP_CMD" "$MAP")

echo "Starting etlded on 127.0.0.1:$PORT (mod=$MOD, $MAP_CMD $MAP, sv_pure=$SV_PURE, sv_fps=$SV_FPS, pmove_fixed=$PMOVE_FIXED, gametype=${GAMETYPE:-default}, homepath=$HOMEPATH)"
# `exec` keeps the etlded PID equal to this script's PID so callers can kill it directly.
# The caller owns $HOMEPATH cleanup when it passes ETGOLD_HOMEPATH (the live harness does).
exec "$ETLDED" "${ARGS[@]}"
