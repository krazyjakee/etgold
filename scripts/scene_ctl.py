#!/usr/bin/env python3
"""Drive a running `etgold-client --watch --control <sock>` instance without relaunching.

Examples:
  # 1. Start one persistent client instance:
  scripts/scene.sh scenes/examples/norddal_states.toml --control /tmp/etgold.sock

  # 2. Query all toggleable brush objects and scenario targets on the loaded map:
  scripts/scene_ctl.py --sock /tmp/etgold.sock "state list"

  # 3. Move camera, toggle event states, and capture multiple shots in a single pass:
  scripts/scene_ctl.py --sock /tmp/etgold.sock \
    -c "cam 5632 4200 1850 5632 5376 1650" \
    -c "state avalanche idle" \
    -c "shot road_clear" \
    -c "state avalanche buried" \
    -c "shot road_buried" \
    -c "state storm on" \
    -c "shot road_buried_storm" \
    -c "cam cutscene axis 3.5" \
    -c "state cutscene axis 3.5" \
    -c "state fog off" \
    -c "shot exit_overview_nofog"

  # 4. Or pipe a script of commands via stdin / --batch:
  scripts/scene_ctl.py --sock /tmp/etgold.sock --batch commands.txt
"""

import argparse
import json
import os
import socket
import sys
import time


def connect_with_retry(sock_path: str, wait_secs: float) -> socket.socket:
    deadline = time.monotonic() + max(0.0, wait_secs)
    last_err: OSError | None = None
    while True:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            s.connect(sock_path)
            return s
        except OSError as err:
            s.close()
            last_err = err
            if time.monotonic() >= deadline:
                raise SystemExit(
                    f"ERROR: failed to connect to control socket '{sock_path}': {last_err}"
                )
            time.sleep(0.1)


def send_commands(
    sock_path: str, commands: list[str], wait_secs: float, raw_json: bool
) -> int:
    clean = [
        line.strip()
        for line in commands
        if line.strip() and not line.strip().startswith(("#", "//"))
    ]
    if not clean:
        return 0

    sock = connect_with_retry(sock_path, wait_secs)
    try:
        reader = sock.makefile("r", encoding="utf-8", errors="replace")
        writer = sock.makefile("w", encoding="utf-8")
        for cmd in clean:
            writer.write(cmd + "\n")
            writer.flush()
            reply_line = reader.readline()
            if not reply_line:
                print(
                    f"ERROR: connection closed while awaiting reply for: {cmd}",
                    file=sys.stderr,
                )
                return 1
            if raw_json:
                print(reply_line.rstrip("\r\n"))
            try:
                data = json.loads(reply_line)
            except json.JSONDecodeError as err:
                print(
                    f"ERROR: invalid JSON reply for '{cmd}': {err} ({reply_line!r})",
                    file=sys.stderr,
                )
                return 1
            if not data.get("ok", False):
                if not raw_json:
                    print(
                        f"ERROR [{cmd}]: {data.get('error', 'unknown error')}",
                        file=sys.stderr,
                    )
                return 1
            if not raw_json:
                if "path" in data:
                    print(f"CAPTURED {data['path']} (gen={data.get('generation')})")
                elif "files" in data:
                    print(
                        f"BATCH gen={data.get('generation')} "
                        f"reloaded={data.get('map_reloaded')} "
                        f"files={len(data['files'])}"
                    )
                    for path in data["files"]:
                        print(f"  {path}")
                elif "output" in data:
                    print(data["output"])
                else:
                    print(f"OK {cmd}")
        return 0
    finally:
        sock.close()


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Send live camera, event-state, and screenshot commands to a running ETGold --watch instance."
    )
    parser.add_argument(
        "--sock",
        default=os.environ.get("ETGOLD_CONTROL_SOCK", "/tmp/etgold.sock"),
        help="Path to the --control Unix domain socket (default: $ETGOLD_CONTROL_SOCK or /tmp/etgold.sock)",
    )
    parser.add_argument(
        "-c",
        "--cmd",
        action="append",
        default=[],
        help="Control command to execute (may be passed multiple times)",
    )
    parser.add_argument(
        "-b",
        "--batch",
        help="Read newline-delimited commands from FILE ('-' for stdin)",
    )
    parser.add_argument(
        "--wait",
        type=float,
        default=10.0,
        help="Seconds to wait for the control socket to appear (default: 10.0)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print raw JSON replies from the client",
    )
    parser.add_argument(
        "positional",
        nargs="*",
        help="Single command (or multiple quoted commands) to send",
    )
    args = parser.parse_args()

    commands: list[str] = list(args.cmd)
    if args.positional:
        commands.extend(args.positional)
    if args.batch is not None:
        if args.batch == "-":
            commands.extend(sys.stdin.read().splitlines())
        else:
            with open(args.batch, "r", encoding="utf-8") as fh:
                commands.extend(fh.read().splitlines())
    elif not commands and not sys.stdin.isatty():
        commands.extend(sys.stdin.read().splitlines())

    if not commands:
        parser.print_help(sys.stderr)
        return 2

    return send_commands(args.sock, commands, args.wait, args.json)


if __name__ == "__main__":
    raise SystemExit(main())
