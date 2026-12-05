#!/bin/bash
set -euo pipefail

args=(
    --basepath "${FS_BASEPATH:-/legacy/server}"
    --homepath "${FS_HOMEPATH:-/legacy/homepath}"
    --port "${NET_PORT:-27960}"
)

if [ -n "${FS_GAME:-}" ]; then
    args+=(--fs-game "$FS_GAME")
fi

# Unlike etlded, etgold-ded leaves sv_master1 unset by default; default to
# master.etlegacy.com unless SV_MASTER1 is explicitly cleared.
if [ "${SV_MASTER1+x}" != "x" ]; then
    args+=(+set sv_master1 master.etlegacy.com)
elif [ -n "$SV_MASTER1" ]; then
    args+=(+set sv_master1 "$SV_MASTER1")
fi

CONFIG="${SERVER_CONFIG:-etl_server.cfg}"
if [ -n "$CONFIG" ]; then
    args+=(+exec "$CONFIG")
fi

exec /usr/local/bin/etgold-ded "${args[@]}" "$@"
