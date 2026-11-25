# Local `etlded` Integration Test Harness

This directory provides reproducible helpers for running a local **ET:Legacy dedicated server (`etlded`)** during ETGold integration testing (Protocol 84 handshake, `sv_pure 1` pak checksum verification, and differential `bg_pmove` physics checks).

## Prerequisites

- A local Wolfenstein: Enemy Territory / ET:Legacy installation containing `etlded.x86_64` and `etmain/pak0.pk3`, `pak1.pk3`, `pak2.pk3`.
- Retail `.pk3` files are **never committed** to this repository; they are read directly from `ETGOLD_ET_DIR` (defaults to `$HOME/etlegacy`).

## Usage

```bash
# Start a local etlded server on 127.0.0.1:27969 running oasis (legacy, sv_pure 1, pmove_fixed 1)
./scripts/etlded/run_test_server.sh

# Run with the ET:Legacy mod on goldrush with custom port
ETGOLD_MOD=legacy ETGOLD_MAP=goldrush ETGOLD_PORT=27970 ./scripts/etlded/run_test_server.sh
```

## Environment Variables

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `ETGOLD_ET_DIR` | `$HOME/etlegacy` | Base ET:Legacy directory containing `etmain/` |
| `ETGOLD_ETLDED` | `$ETGOLD_ET_DIR/etlded.x86_64` | Path to dedicated server binary |
| `ETGOLD_MOD` | `legacy` | `fs_game` mod (`etmain` or `legacy`) |
| `ETGOLD_MAP` | `oasis` | Initial map to load |
| `ETGOLD_PORT` | `27969` | Localhost UDP port |
| `ETGOLD_SV_PURE` | `1` | Enable (`1`) or disable (`0`) pure-server pak verification |
| `ETGOLD_HOMEPATH` | temporary directory | Isolated writable homepath (the caller cleans it up; the script `exec`s etlded) |
| `ETGOLD_MAP_CMD` | `map` | `map` or `devmap` (cheats, needed for `setviewpos`) |
| `ETGOLD_SV_FPS` | `20` | `sv_fps` |
| `ETGOLD_PMOVE_FIXED` | `1` | `pmove_fixed` |
| `ETGOLD_PMOVE_MSEC` | `8` | `pmove_msec` |
| `ETGOLD_GAMETYPE` | mod default | `g_gametype` |
| `ETGOLD_RCON_PASSWORD` | unset | `rconpassword` |
| `ETGOLD_EXTRA_ARGS` | unset | Extra whitespace-separated `+set name value` arguments |

## Golden Packet Capture Helper

To record UDP Protocol 84 captures against the local test server for unit test vectors:

```bash
tcpdump -i lo -w /tmp/etgold_handshake.pcap udp port 27969
```

## Rust Integration Test Discovery

Rust integration tests in `etgold-vfs`, `etgold-net`, and `etgold-physics` inspect `ETGOLD_ET_DIR` (falling back to `$HOME/etlegacy`). When retail assets or `etlded` are absent (such as in clean CI containers), those live tests print a skip notice and return early while synthetic unit tests always execute.

The live compatibility / differential physics harness (`crates/etgold-cgame/tests/live_etlded.rs`, issue #111) starts its own servers through this script on ephemeral ports; see `docs/testing-live-harness.md`.
