#!/usr/bin/env python3
"""Stamp deterministic SHA-256 cache-busting query hashes into the ETGold website.

Updates `index.html` in the given website checkout directory so:
- `styles.css?v=<hash>` tracks the exact content of `styles.css`
- `app.js?v=<hash>` tracks the exact content of `app.js`
- `data-gallery-v="<hash>"` and initial `assets/gallery/*.webp?v=<hash>` URLs track
  `assets/gallery/gallery.json` and all `assets/gallery/*.webp` files

Usage:
  python3 scripts/gallery/stamp_site_hashes.py <gh-pages-dir>
"""

from __future__ import annotations

import argparse
import hashlib
import re
import sys
from pathlib import Path

HASH_LEN = 10


def file_hash(path: Path) -> str:
    h = hashlib.sha256()
    h.update(path.read_bytes())
    return h.hexdigest()[:HASH_LEN]


def gallery_hash(gallery_dir: Path) -> str | None:
    if not gallery_dir.is_dir():
        return None
    files = sorted(
        p
        for p in gallery_dir.iterdir()
        if p.is_file()
        and (p.name == "gallery.json" or p.suffix.lower() in (".webp", ".mp4"))
    )
    if not files:
        return None
    h = hashlib.sha256()
    for p in files:
        h.update(p.name.encode("utf-8"))
        h.update(b"\0")
        with p.open("rb") as fh:
            for chunk in iter(lambda: fh.read(1024 * 1024), b""):
                h.update(chunk)
        h.update(b"\0")
    return h.hexdigest()[:HASH_LEN]


def stamp_site(site_dir: Path) -> tuple[str, str, str | None]:
    index_path = site_dir / "index.html"
    css_path = site_dir / "styles.css"
    js_path = site_dir / "app.js"

    for required in (index_path, css_path, js_path):
        if not required.is_file():
            sys.exit(f"ERROR: required website file not found: {required}")

    css_v = file_hash(css_path)
    js_v = file_hash(js_path)
    gal_v = gallery_hash(site_dir / "assets" / "gallery")

    html = index_path.read_text(encoding="utf-8")

    # 1. styles.css?v=<hash>
    html_new, css_n = re.subn(
        r'href="styles\.css(?:\?v=[0-9a-f]+)?"',
        f'href="styles.css?v={css_v}"',
        html,
    )
    if css_n == 0:
        sys.exit(f"ERROR: could not find styles.css link in {index_path}")
    html = html_new

    # 2. app.js?v=<hash> (plus data-gallery-v="<hash>" when gallery assets exist)
    script_repl = (
        f'<script src="app.js?v={js_v}" data-gallery-v="{gal_v}"></script>'
        if gal_v
        else f'<script src="app.js?v={js_v}"></script>'
    )
    html_new, js_n = re.subn(
        r'<script\s+src="app\.js(?:\?v=[0-9a-f]+)?"(?:\s+data-gallery-v="[0-9a-f]*")?\s*></script>',
        script_repl,
        html,
    )
    if js_n == 0:
        sys.exit(f"ERROR: could not find app.js script tag in {index_path}")
    html = html_new

    # 3. Initial assets/gallery/*.webp?v=<hash> tags in index.html
    if gal_v:
        html = re.sub(
            r'src="(assets/gallery/[^"?]+\.webp)(?:\?v=[0-9a-f]+)?"',
            rf'src="\1?v={gal_v}"',
            html,
        )

    index_path.write_text(html, encoding="utf-8")
    return css_v, js_v, gal_v


def main() -> int:
    parser = argparse.ArgumentParser(description="Stamp content hashes into ETGold website assets.")
    parser.add_argument("site_dir", type=Path, help="Path to gh-pages website directory")
    args = parser.parse_args()

    css_v, js_v, gal_v = stamp_site(args.site_dir)
    print(f"Stamped {args.site_dir / 'index.html'}: css={css_v}, js={js_v}, gallery={gal_v or 'none'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
