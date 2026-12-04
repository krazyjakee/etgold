#!/usr/bin/env python3
"""Builder shim for `assault_footbridge_unbuilt`: the geometry lives in ../assault_footbridge/build.py
(shared constants keep the stub bents, piles and origin identical to the built bridge).

Usage:
    blender --background --python maps/iron_valley/props/assault_footbridge_unbuilt/build.py -- \
      [--preview-manifest /tmp/.../textures.json]
"""

import importlib.util
import sys
from pathlib import Path

_path = Path(__file__).resolve().parent.parent / "assault_footbridge" / "build.py"
_spec = importlib.util.spec_from_file_location("assault_footbridge_build", _path)
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)

if __name__ == "__main__":
    if "--" not in sys.argv:
        sys.argv.append("--")
    sys.argv += ["--variant", "unbuilt"]
    _mod.main()
