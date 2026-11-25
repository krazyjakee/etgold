#!/usr/bin/env bash
# Launch a local ephemeral ET:Legacy dedicated server (etlded) for ETGold integration testing.
# Never commits or copies retail .pk3 assets into the repository; mounts user-supplied ET data read-only.
set -euo pipefail

ET_DIR="${ETGOLD_ET_DIR:-$HOME/etlegacy}"
ETLDED="${ETGOLD_ETLDED:-$ET_DIR/etlded.x86_64}"
MOD="${ETGOLD_MOD:-legacy}"
MAP="${ETGOLD_MAP:-oasis}"
PORT="${ETGOLD_PORT:-27969}"
SV_PURE="${ETGOLD_SV_PURE:-1}"
HOMEPATH="${ETGOLD_HOMEPATH:-$(mktemp -d -t etgold-etlded-XXXXXX)}"

if [[ ! -x "$ETLDED" ]]; then
  echo "ERROR: etlded binary not found or not executable at: $ETLDED" >&2
  echo "Set ETGOLD_ET_DIR or ETGOLD_ETLDED to your local ET:Legacy installation." >&2
  exit 1
fi

if [[ ! -f "$ET_DIR/etmain/pak0.pk3" ]]; then
  echo "ERROR: pak0.pk3 not found under $ET_DIR/etmain" >&2
  exit 1
fi

cleanup() {
  if [[ -n "${SERVER_PID:-}" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ -z "${ETGOLD_KEEP_HOMEPATH:-}" && -d "$HOMEPATH" ]]; then
    rm -rf "$HOMEPATH"
  fi
}
trap cleanup EXIT INT TERM

echo "Starting etlded on 127.0.0.1:$PORT (mod=$MOD, map=$MAP, sv_pure=$SV_PURE, homepath=$HOMEPATH)"
exec "$ETLDED" \
  +set dedicated 1 \
  +set net_ip 127.0.0.1 \
  +set net_port "$PORT" \
  +set fs_basepath "$ET_DIR" \
  +set fs_homepath "$HOMEPATH" \
  +set fs_game "$MOD" \
  +set sv_pure "$SV_PURE" \
  +set sv_maxclients 16 \
  +set pmove_fixed 1 \
  +set pmove_msec 8 \
  +set g_warmup 0 \
  +set sv_lanForceRate 1 \
  +set com_hunkMegs 128 \
  +map "$MAP"
