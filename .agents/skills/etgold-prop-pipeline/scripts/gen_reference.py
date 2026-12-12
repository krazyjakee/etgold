#!/usr/bin/env python3
"""Generate a W:ET-authentic prop turnaround reference image via `agy` or `codex` CLI
(or emit the exact prompt for an active Antigravity session's `image-generator` subagent).
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
from pathlib import Path


def build_reference_prompt(
    map_name: str, prop_name: str, desc: str, size: str | None, extra_notes: str | None
) -> str:
    size_line = f"Target game dimensions: {size} (id Tech 3 units, 32 units = 1 meter)." if size else ""
    extra_line = f"Additional requirements: {extra_notes}" if extra_notes else ""
    return "\n".join(
        line
        for line in [
            f"Create a clean 3D game asset turnaround concept reference sheet for the prop '{prop_name}' for the map '{map_name}' in Wolfenstein: Enemy Territory (2003 WWII multiplayer FPS).",
            f"Subject: {desc}",
            size_line,
            "Show a single buildable asset in three consistent views on a neutral grey sheet. "
            "Use a large three-quarter view and aligned orthographic front and side elevations "
            "at the same scale as each other, on a common baseline. Leave margin around every extremity.",
            "Keep the same dimensions, handedness, part counts, openings, attachment points and "
            "surface markings in every view. Show the base contact and the depth of recesses. "
            "No labels, scenery, measurement text, watermarks or cropping.",
            "Aim for a finished, crisp id Tech 3 asset. Preserve the broad silhouette and negative "
            "spaces, then show distinctive secondary forms and how they connect. Keep fine surface "
            "detail subordinate and realistic at player scale.",
            "Use the specified biome and period palette, restrained diffuse textures, subtle edge "
            "highlights and directional grain. Place wear where handling, exposure or ground contact "
            "explains it. Avoid uniform grunge, featureless blocks, glossy plastic and neon.",
            "Use neutral directional light with gentle fill. Keep structural detail legible in shade.",
            extra_line,
        ]
        if line
    )


def pick_backend(requested: str) -> str:
    if requested != "auto":
        return requested
    if shutil.which("agy"):
        return "agy"
    if shutil.which("codex"):
        return "codex"
    return "none"


def run_cli_generation(backend: str, prompt: str, out_path: Path) -> int:
    out_path = out_path.resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    cli_instruction = (
        f"Generate a PNG reference image matching the brief below and save it to exactly:\n"
        f"{out_path}\n\n"
        f"Brief:\n{prompt}\n\n"
        f"When done, print only the saved file path."
    )

    if backend == "agy":
        exe = shutil.which("agy")
        if not exe:
            print("ERROR: `agy` CLI not found in PATH.", file=sys.stderr)
            return 2
        cmd = [exe, "--print", cli_instruction]
    elif backend == "codex":
        exe = shutil.which("codex")
        if not exe:
            print("ERROR: `codex` CLI not found in PATH.", file=sys.stderr)
            return 2
        cmd = [exe, "exec", cli_instruction]
    else:
        print(
            "ERROR: Neither `agy` nor `codex` CLI was found in PATH. "
            "Use --prompt-only and pass the prompt to the image-generator subagent.",
            file=sys.stderr,
        )
        return 2

    print(f"Running {backend} CLI to generate reference image -> {out_path}", file=sys.stderr)
    proc = subprocess.run(cmd, check=False)
    if proc.returncode != 0:
        print(f"ERROR: {backend} CLI exited with code {proc.returncode}.", file=sys.stderr)
        return proc.returncode
    if not out_path.is_file() or out_path.stat().st_size == 0:
        print(
            f"ERROR: {backend} CLI finished but did not write a non-empty image at {out_path}.",
            file=sys.stderr,
        )
        return 1
    print(str(out_path))
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate W:ET prop turnaround reference image")
    parser.add_argument("--map", required=True, dest="map_name", help="Owning map name (e.g. ironvalley)")
    parser.add_argument("--prop", required=True, dest="prop_name", help="Prop stem (snake_case)")
    parser.add_argument("--desc", required=True, help="Concise visual description of the prop")
    parser.add_argument("--size", help="Dimensions in id units (e.g. 64x48x40u)")
    parser.add_argument("--notes", help="Extra construction or style notes")
    parser.add_argument(
        "--backend",
        choices=("auto", "agy", "codex"),
        default="auto",
        help="CLI backend to invoke (ignored with --prompt-only)",
    )
    parser.add_argument("--out", help="Destination PNG path (required unless --prompt-only)")
    parser.add_argument(
        "--prompt-only",
        action="store_true",
        help="Print the W:ET reference prompt to stdout without running an external CLI",
    )
    args = parser.parse_args()

    prompt = build_reference_prompt(args.map_name, args.prop_name, args.desc, args.size, args.notes)
    if args.prompt_only:
        print(prompt)
        return 0

    if not args.out:
        print("ERROR: --out <path/to/reference.png> is required unless --prompt-only is set.", file=sys.stderr)
        return 2

    backend = pick_backend(args.backend)
    return run_cli_generation(backend, prompt, Path(args.out))


if __name__ == "__main__":
    raise SystemExit(main())
