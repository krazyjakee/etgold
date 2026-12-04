#!/usr/bin/env python3
"""Builder shim for `depot_fuel_pumps_destroyed`: the geometry lives in
../depot_fuel_pumps/build.py (shared plinth, tank and pump dimensions keep both states aligned).

Usage:
    blender --background --python maps/iron_valley/props/depot_fuel_pumps_destroyed/build.py -- \
      [--preview-manifest /tmp/.../textures.json]
"""

import importlib.util
import sys
from pathlib import Path

_path = Path(__file__).resolve().parent.parent / "depot_fuel_pumps" / "build.py"
_spec = importlib.util.spec_from_file_location("depot_fuel_pumps_build", _path)
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)

if __name__ == "__main__":
    if "--" not in sys.argv:
        sys.argv.append("--")
    sys.argv += ["--variant", "destroyed"]
    _mod.main()
