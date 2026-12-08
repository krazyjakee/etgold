#!/usr/bin/env python3
"""Audit stock IBSP v47 map shaders & referenced MD3/MDC prop textures against HD/PBR packs.

Reads a user's local `pak0.pk3` (read-only) and optional HD diffuse / PBR sidecar `.pk3` packs
to list every map surface and `misc_gamemodel` texture that:
  1. Has no HD diffuse override in `--hd-pk3`,
  2. Falls back to a tiny (`<= 64px` or `<= 128px`) lossy `.jpg` in `pak0.pk3`, or
  3. Has no authored PBR sidecar (`_n` / `_orm`) in `--pbr-pk3`.

Usage:
  python3 scripts/hd_pack/audit_map_coverage.py \\
      --pak0 /path/to/etmain/pak0.pk3 \\
      --maps battery oasis goldrush radar fueldump railgun \\
      --hd-pk3 /path/to/z_etgold_hd_v1.pk3 \\
      --pbr-pk3 /path/to/z_etgold_pbr_v1.pk3 \\
      --json-out /tmp/hd_coverage_report.json
"""

from __future__ import annotations

import argparse
import io
import json
import re
import struct
import sys
import zipfile
from pathlib import Path

try:
    from PIL import Image
except ImportError as exc:
    sys.exit(f"ERROR: Pillow is required (`pip install pillow`): {exc}")


IMAGE_EXTS = (".tga", ".jpg", ".jpeg", ".png", ".webp", ".dds")
SKIP_PREFIXES = ("textures/common/", "textures/skies/", "textures/sfx/", "noshader")
MODEL_RE = re.compile(rb'"(?:model|model2)"\s+"([^"]+)"')
SKIN_RE = re.compile(rb'"skin"\s+"([^"]+)"')
SCRIPT_ASSET_RE = re.compile(r'(models/[^\s"\']+\.(?:md3|mdc|skin))', re.IGNORECASE)


def stem_of(path: str) -> str:
    norm = path.strip().replace("\\", "/").lstrip("/").lower()
    if "." in norm.rsplit("/", 1)[-1]:
        return norm.rsplit(".", 1)[0]
    return norm


def parse_bsp_references(bsp_bytes: bytes) -> tuple[set[str], set[str], set[str]]:
    """Extract shader stems, MD3/MDC model paths (`model` & `model2`), and `.skin` paths."""
    if len(bsp_bytes) < 8 + 17 * 8 or bsp_bytes[:4] != b"IBSP":
        return set(), set(), set()
    # Lump 0 = entities, Lump 1 = shaders (72 bytes each: 64-byte name + 2x i32).
    ent_off, ent_len = struct.unpack_from("<ii", bsp_bytes, 8)
    sh_off, sh_len = struct.unpack_from("<ii", bsp_bytes, 16)

    shaders: set[str] = set()
    if sh_off >= 0 and sh_len > 0 and sh_off + sh_len <= len(bsp_bytes):
        for pos in range(sh_off, sh_off + sh_len - 71, 72):
            raw = bsp_bytes[pos : pos + 64].split(b"\x00", 1)[0]
            name = raw.decode("ascii", errors="ignore").strip().replace("\\", "/").lower()
            if name and not any(name.startswith(p) for p in SKIP_PREFIXES):
                shaders.add(stem_of(name))

    models: set[str] = set()
    skins: set[str] = set()
    if ent_off >= 0 and ent_len > 0 and ent_off + ent_len <= len(bsp_bytes):
        ent_blob = bsp_bytes[ent_off : ent_off + ent_len]
        for match in MODEL_RE.finditer(ent_blob):
            m = match.group(1).decode("ascii", errors="ignore").strip().replace("\\", "/").lower()
            if m and not m.startswith("*") and (m.endswith(".md3") or m.endswith(".mdc")):
                models.add(m)
        for match in SKIN_RE.finditer(ent_blob):
            sk = match.group(1).decode("ascii", errors="ignore").strip().replace("\\", "/").lower()
            if sk and sk.endswith(".skin"):
                skins.add(sk)
    return shaders, models, skins


def parse_bsp_shaders_and_models(bsp_bytes: bytes) -> tuple[set[str], set[str]]:
    shaders, models, _ = parse_bsp_references(bsp_bytes)
    return shaders, models


def parse_skin_shaders(skin_text: str) -> set[str]:
    out: set[str] = set()
    for raw_line in skin_text.splitlines():
        line = raw_line.split("//", 1)[0].strip()
        if not line or "," not in line:
            continue
        _, sh = line.split(",", 1)
        sh = sh.strip().replace("\\", "/").lower()
        if sh and not sh.startswith("tag_") and not any(sh.startswith(p) for p in SKIP_PREFIXES):
            out.add(stem_of(sh))
    return out


def parse_script_references(script_text: str) -> tuple[set[str], set[str]]:
    models: set[str] = set()
    skins: set[str] = set()
    for match in SCRIPT_ASSET_RE.finditer(script_text):
        path = match.group(1).strip().replace("\\", "/").lower()
        if path.endswith(".skin"):
            skins.add(path)
        else:
            models.add(path)
    return models, skins


def parse_shader_map_refs(zp: zipfile.ZipFile) -> dict[str, set[str]]:
    shader_to_tex: dict[str, set[str]] = {}
    map_re = re.compile(
        r"^\s*(?:clampmap|map|implicitmap|implicitmask|implicitblend)\s+(\S+)", re.IGNORECASE
    )
    anim_re = re.compile(r"^\s*(?:clamp)?animmap\s+\S+\s+(.+)", re.IGNORECASE)
    for n in zp.namelist():
        if n.lower().startswith("scripts/") and n.lower().endswith(".shader"):
            text = zp.read(n).decode("latin1", errors="ignore")
            cur_sh = None
            depth = 0
            for raw_line in text.splitlines():
                line = raw_line.split("//", 1)[0].strip()
                if not line:
                    continue
                if depth == 0 and "{" not in line and "}" not in line:
                    cur_sh = stem_of(line)
                    shader_to_tex.setdefault(cur_sh, set())
                elif line == "{":
                    depth += 1
                elif line == "}":
                    depth = max(0, depth - 1)
                    if depth == 0:
                        cur_sh = None
                else:
                    if "{" in line:
                        depth += line.count("{")
                    if "}" in line:
                        depth = max(0, depth - line.count("}"))
                    m = map_re.match(line)
                    if m and cur_sh:
                        val = m.group(1)
                        if val == "-":
                            shader_to_tex[cur_sh].add(cur_sh)
                        elif not val.startswith("$"):
                            shader_to_tex[cur_sh].add(stem_of(val))
                    am = anim_re.match(line)
                    if am and cur_sh:
                        for tok in am.group(1).split():
                            if not tok.startswith("$"):
                                shader_to_tex[cur_sh].add(stem_of(tok))
    return shader_to_tex


def parse_md3_or_mdc_shaders(data: bytes) -> set[str]:
    if len(data) < 108:
        return set()
    magic = data[:4]
    if magic == b"IDP3":
        # MD3 header: ident(4), ver(4), name(64), flags(4), numFrames(4), numTags(4),
        # numSurfaces(4 @ 84), numSkins(4), ofsFrames(4), ofsTags(4), ofsSurfaces(4 @ 100)
        num_surfaces = struct.unpack_from("<i", data, 84)[0]
        off = struct.unpack_from("<i", data, 100)[0]
        shader_stride = 68
        num_shaders_off = 76
        ofs_shaders_off = 92
        ofs_end_off = 104
    elif magic == b"IDPC":
        if len(data) < 112:
            return set()
        # MDC header: ident(4), ver(4), name(64), flags(4), numFrames(4), numTags(4),
        # numSurfaces(4 @ 84), numSkins(4), ofsFrames(4), ofsTagNames(4), ofsTags(4),
        # ofsSurfaces(4 @ 104); surface ofsEnd is at byte 120.
        num_surfaces = struct.unpack_from("<i", data, 84)[0]
        off = struct.unpack_from("<i", data, 104)[0]
        shader_stride = 68
        num_shaders_off = 80
        ofs_shaders_off = 96
        ofs_end_off = 120
    else:
        return set()

    out: set[str] = set()
    cur = off
    for _ in range(max(0, min(num_surfaces, 256))):
        if cur < 0 or cur + ofs_end_off + 4 > len(data):
            break
        num_sh = struct.unpack_from("<i", data, cur + num_shaders_off)[0]
        ofs_sh = struct.unpack_from("<i", data, cur + ofs_shaders_off)[0]
        ofs_end = struct.unpack_from("<i", data, cur + ofs_end_off)[0]
        for s_idx in range(max(0, min(num_sh, 64))):
            p = cur + ofs_sh + s_idx * shader_stride
            if 0 <= p and p + 64 <= len(data):
                raw = data[p : p + 64].split(b"\x00", 1)[0]
                name = raw.decode("ascii", errors="ignore").strip().replace("\\", "/").lower()
                if name and not any(name.startswith(pref) for pref in SKIP_PREFIXES):
                    out.add(stem_of(name))
        if ofs_end <= 0:
            break
        cur += ofs_end
    return out


def index_pk3_images(pk3_path: Path | None) -> dict[str, str]:
    if pk3_path is None or not pk3_path.is_file():
        return {}
    with zipfile.ZipFile(pk3_path) as zf:
        return {
            stem_of(n): n
            for n in zf.namelist()
            if n.lower().endswith(IMAGE_EXTS)
        }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--pak0", type=Path, required=True, help="Path to local pak0.pk3")
    ap.add_argument(
        "--maps",
        nargs="+",
        default=["battery", "oasis", "goldrush", "radar", "fueldump", "railgun"],
        help="Map stems to audit (default: all 6 stock maps)",
    )
    ap.add_argument("--hd-pk3", type=Path, default=None, help="Optional HD diffuse .pk3")
    ap.add_argument("--pbr-pk3", type=Path, default=None, help="Optional PBR sidecar .pk3")
    ap.add_argument("--json-out", type=Path, default=None, help="Optional JSON report path")
    args = ap.parse_args(argv)

    hd_index = index_pk3_images(args.hd_pk3)
    pbr_index = index_pk3_images(args.pbr_pk3)
    report: dict[str, object] = {}

    with zipfile.ZipFile(args.pak0) as pak0:
        pak_lower = {n.lower(): n for n in pak0.namelist()}
        pak_img_stems = {
            stem_of(n): n for n in pak0.namelist() if n.lower().endswith(IMAGE_EXTS)
        }
        shader_to_tex = parse_shader_map_refs(pak0)

        for map_name in args.maps:
            bsp_entry = pak_lower.get(f"maps/{map_name.lower()}.bsp")
            if not bsp_entry:
                print(f"WARN: maps/{map_name}.bsp not found in {args.pak0}", file=sys.stderr)
                continue
            bsp_shaders, model_paths, skin_paths = parse_bsp_references(pak0.read(bsp_entry))
            script_entry = pak_lower.get(f"maps/{map_name.lower()}.script")
            if script_entry:
                sc_models, sc_skins = parse_script_references(
                    pak0.read(script_entry).decode("latin1", errors="ignore")
                )
                model_paths |= sc_models
                skin_paths |= sc_skins

            model_shaders: set[str] = set()
            for mp in sorted(model_paths):
                ent = pak_lower.get(mp)
                if ent:
                    model_shaders |= parse_md3_or_mdc_shaders(pak0.read(ent))
            for sp in sorted(skin_paths):
                ent = pak_lower.get(sp)
                if ent:
                    model_shaders |= parse_skin_shaders(
                        pak0.read(ent).decode("latin1", errors="ignore")
                    )

            expanded: set[str] = set()
            for sh in bsp_shaders | model_shaders:
                tex_refs = shader_to_tex.get(sh)
                if tex_refs:
                    expanded |= tex_refs
                if sh in pak_img_stems or not tex_refs:
                    expanded.add(sh)
            all_shaders = sorted(t for t in expanded if t in pak_img_stems)
            missing_hd: list[dict[str, object]] = []
            missing_pbr: list[str] = []
            tiny_jpegs: list[dict[str, object]] = []

            for sh in all_shaders:
                has_hd = sh in hd_index
                has_pbr = f"{sh}_n" in pbr_index or f"{sh}_orm" in pbr_index
                if not has_pbr:
                    missing_pbr.append(sh)
                if not has_hd:
                    stock_file = pak_img_stems.get(sh)
                    dims = None
                    is_jpg = bool(
                        stock_file and stock_file.lower().endswith((".jpg", ".jpeg"))
                    )
                    if stock_file:
                        try:
                            with Image.open(io.BytesIO(pak0.read(stock_file))) as im:
                                dims = list(im.size)
                        except Exception:
                            dims = None
                    entry = {
                        "shader": sh,
                        "stock_file": stock_file,
                        "dims": dims,
                        "is_jpeg": is_jpg,
                    }
                    missing_hd.append(entry)
                    if is_jpg and dims and max(dims) <= 128:
                        tiny_jpegs.append(entry)

            report[map_name] = {
                "total_shaders": len(all_shaders),
                "missing_hd_count": len(missing_hd),
                "missing_pbr_count": len(missing_pbr),
                "tiny_jpeg_fallbacks": tiny_jpegs,
                "missing_hd": missing_hd,
            }
            print(
                f"{map_name:10s}: total={len(all_shaders):3d}  "
                f"missing_hd={len(missing_hd):3d}  "
                f"tiny_jpegs(<=128)={len(tiny_jpegs):2d}  "
                f"missing_pbr={len(missing_pbr):3d}"
            )

    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(report, indent=2), encoding="utf-8")
        print(f"Wrote audit report: {args.json_out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
