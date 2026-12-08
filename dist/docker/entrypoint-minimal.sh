#!/bin/bash
set -euo pipefail

args=(
    --basepath "${FS_BASEPATH:-/etgold/server}"
    --homepath "${FS_HOMEPATH:-/etgold/homepath}"
    --port "${NET_PORT:-27960}"
)

if [ -n "${FS_GAME:-}" ]; then
    args+=(--fs-game "$FS_GAME")
fi

# Unlike etlded, etgold-ded leaves sv_master1..2 unset by default; default to
# master.etlegacy.com and etmaster.idsoftware.com unless explicitly cleared.
if [ "${SV_MASTER1+x}" != "x" ]; then
    args+=(+set sv_master1 master.etlegacy.com)
elif [ -n "$SV_MASTER1" ]; then
    args+=(+set sv_master1 "$SV_MASTER1")
fi

if [ "${SV_MASTER2+x}" != "x" ]; then
    args+=(+set sv_master2 etmaster.idsoftware.com)
elif [ -n "$SV_MASTER2" ]; then
    args+=(+set sv_master2 "$SV_MASTER2")
fi

if [ -n "${SERVER_CONFIG:-}" ]; then
    args+=(+exec "$SERVER_CONFIG")
fi

exec /usr/local/bin/etgold-ded "${args[@]}" "$@"
