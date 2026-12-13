#!/usr/bin/env python3
"""Run the ETGold prop validator over Dublon Island kit pieces and vehicles.

The GLBs live under src/models/... (their packaged VFS paths) while prop.toml metadata lives
beside the build scripts, so each prop is staged into a scratch directory (prop.toml copy +
symlinks to its GLBs) and validated with .agents/skills/etgold-prop-pipeline/scripts/
validate_prop.py. Prints one summary line per prop; exit code 1 if any prop has errors.

Usage:  python3 -I maps/dublonisland/props/validate_kit.py [--verbose]
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

PROPS = Path(__file__).resolve().parent
MAP = PROPS.parent
REPO = next(p for p in [PROPS, *PROPS.parents]
            if (p / ".agents/skills/etgold-prop-pipeline/scripts/validate_prop.py").is_file())
VALIDATOR = REPO / ".agents/skills/etgold-prop-pipeline/scripts/validate_prop.py"
SCRATCH = Path("/var/tmp/dublon_validate")

# (prop.toml dir, lod0 glb, lod1 glb)
GROUPS = []
for d in sorted((PROPS / "tunnels").glob("*/prop.toml")):
    n = d.parent.name
    GROUPS.append((d.parent, MAP / f"src/models/dublonisland/tunnels/{n}.glb",
                   MAP / f"src/models/dublonisland/tunnels/{n}_lod1.glb"))
for sub, out in (("foliage", "src/models/dublonisland/foliage"), ("military", "src/models/dublonisland/props"),
                 ("buildings", "src/models/dublonisland/buildings"), ("maritime", "src/models/dublonisland/props"),
                 ("interiors", "src/models/dublonisland/props"), ("dressing", "src/models/dublonisland/props")):
    for d in sorted((PROPS / sub).glob("*/prop.toml")):
        n = d.parent.name
        GROUPS.append((d.parent, MAP / f"{out}/{n}.glb", MAP / f"{out}/{n}_lod1.glb"))
for d in sorted((PROPS / "vehicles").glob("*/prop.toml")):
    n = d.parent.name
    GROUPS.append((d.parent, MAP / f"src/models/vehicles/{n}_lod0.glb",
                   MAP / f"src/models/vehicles/{n}_lod1.glb"))


def main() -> int:
    verbose = "--verbose" in sys.argv
    bad = 0
    for pdir, lod0, lod1 in GROUPS:
        name = tomllib.loads((pdir / "prop.toml").read_text())["prop"]["name"]
        stage = SCRATCH / name
        if stage.exists():
            shutil.rmtree(stage)
        stage.mkdir(parents=True)
        shutil.copy(pdir / "prop.toml", stage / "prop.toml")
        if not lod0.is_file():
            print(f"{name:28s} MISSING {lod0}")
            bad += 1
            continue
        (stage / f"{name}.glb").symlink_to(lod0)
        if lod1.is_file():
            (stage / f"{name}_lod1.glb").symlink_to(lod1)
        r = subprocess.run([sys.executable, "-I", str(VALIDATOR), str(stage)],
                           capture_output=True, text=True)
        try:
            rep = json.loads(r.stdout)
        except json.JSONDecodeError:
            print(f"{name:28s} VALIDATOR FAILED\n{r.stdout}\n{r.stderr}")
            bad += 1
            continue
        l0, l1 = rep.get("lod0", {}), rep.get("lod1", {})
        size = l0.get("bounds", {}).get("size_et_zup") or l0.get("size_et_zup")
        cols = f"{l0.get('collision_pieces')}+{l0.get('clip_pieces')}clip"
        status = "OK " if rep["ok"] else "ERR"
        print(f"{status} {name:28s} tris {l0.get('triangles')}/{l1.get('triangles')} "
              f"size {size} col {cols} "
              f"warn {len(rep['warnings'])}")
        if not rep["ok"]:
            bad += 1
        if verbose or not rep["ok"]:
            for e in rep["errors"]:
                print("     E:", e)
            for w in rep["warnings"]:
                print("     W:", w)
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
