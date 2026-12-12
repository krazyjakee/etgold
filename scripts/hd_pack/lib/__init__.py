"""Modular library backing `scripts/hd_pack/rebuild_queue.py`."""

from __future__ import annotations

import sys
from pathlib import Path

_HD_PACK_DIR = str(Path(__file__).resolve().parent.parent)
if _HD_PACK_DIR not in sys.path:
    sys.path.insert(0, _HD_PACK_DIR)
