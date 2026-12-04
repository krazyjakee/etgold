#!/usr/bin/env python3
"""Read-only W:ET stock (pak0.pk3) & ETGold HD pack texture browser, preview extractor,
and original PBR map generator for the ETGold prop pipeline.

HARD RULE: Never write copyrighted pak0/HD pixels into the git repository or ~/.etgold.
Extracted preview textures belong strictly in /tmp/etgold-prop-cache/.
"""

from __future__ import annotations

import argparse
import io
import json
import math
import os
import sys
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

try:
    from PIL import Image, ImageDraw, ImageFilter, ImageOps
except ImportError:
    Image = None  # type: ignore[assignment]

IMAGE_EXTS = (".png", ".tga", ".jpg", ".jpeg")
STOCK_ROOTS = ("textures/", "models/")


@dataclass(frozen=True)
class TextureEntry:
    vfs_path: str  # normalized lowercase extensionless VFS path
    source: str  # "hd" or "stock"
    archive: Path
    member: str
    ext: str


def resolve_pak0(et_dir: str | None) -> Path | None:
    candidates: list[Path] = []
    if et_dir:
        base = Path(et_dir).expanduser()
        candidates.extend([base / "etmain" / "pak0.pk3", base / "pak0.pk3"])
    env_dir = os.environ.get("ETGOLD_ET_DIR")
    if env_dir:
        base = Path(env_dir).expanduser()
        candidates.extend([base / "etmain" / "pak0.pk3", base / "pak0.pk3"])
    candidates.extend(
        [
            Path.home() / "etlegacy" / "etmain" / "pak0.pk3",
            Path.home() / ".etlegacy" / "etmain" / "pak0.pk3",
            Path("/usr/share/games/enemy-territory/etmain/pak0.pk3"),
        ]
    )
    for path in candidates:
        if path.is_file():
            return path
    return None


def resolve_hd_pack(hd_pack_arg: str | None, hd_mode: str) -> tuple[Path | None, bool]:
    """Return (hd_pk3_path, active). Strictly read-only."""
    if hd_mode == "off":
        return None, False

    if hd_pack_arg:
        p = Path(hd_pack_arg).expanduser()
        return (p, True) if p.is_file() else (None, False)

    env_pak = os.environ.get("ETGOLD_HD_PACK")
    if env_pak:
        p = Path(env_pak).expanduser()
        return (p, True) if p.is_file() else (None, False)

    home_root = Path(os.environ.get("ETGOLD_HOMEPATH", str(Path.home() / ".etgold"))).expanduser()
    hd_dir = home_root / "etgold-packs" / "etgold-hd"
    pak = hd_dir / "installed" / "z_etgold_hd_v1.pk3"
    if not pak.is_file():
        return None, False
    if hd_mode == "on":
        return pak, True
    # hd_mode == "auto": follow ETGold's `enabled` marker convention (crates/etgold-client/src/ui/hd_textures.rs)
    enabled_marker = hd_dir / "enabled"
    return pak, enabled_marker.is_file()


def normalize_vfs_key(member_name: str) -> tuple[str, str] | None:
    norm = member_name.replace("\\", "/").lstrip("/")
    lower = norm.lower()
    if not lower.startswith(STOCK_ROOTS):
        return None
    for ext in IMAGE_EXTS:
        if lower.endswith(ext):
            stem = lower[: -len(ext)]
            # Skip PBR sidecars (_n, _r, _m, _h, _ao, _orm) when listing diffuse textures
            for suffix in ("_n", "_r", "_m", "_h", "_ao", "_orm"):
                if stem.endswith(suffix):
                    return None
            return stem, ext
    return None


def index_archive(archive: Path, source: str) -> dict[str, TextureEntry]:
    entries: dict[str, TextureEntry] = {}
    ext_rank = {".png": 0, ".tga": 1, ".jpg": 2, ".jpeg": 3}
    with zipfile.ZipFile(archive, "r") as zf:
        for member in zf.namelist():
            parsed = normalize_vfs_key(member)
            if not parsed:
                continue
            stem, ext = parsed
            prev = entries.get(stem)
            if prev is None or ext_rank.get(ext, 9) < ext_rank.get(prev.ext, 9):
                entries[stem] = TextureEntry(
                    vfs_path=stem,
                    source=source,
                    archive=archive,
                    member=member,
                    ext=ext,
                )
    return entries


def build_catalog(
    et_dir: str | None, hd_pack_arg: str | None, hd_mode: str
) -> tuple[dict[str, TextureEntry], dict[str, TextureEntry], dict[str, str]]:
    pak0 = resolve_pak0(et_dir)
    hd_pak, hd_active = resolve_hd_pack(hd_pack_arg, hd_mode)

    stock_map = index_archive(pak0, "stock") if pak0 else {}
    hd_map = index_archive(hd_pak, "hd") if (hd_pak and hd_active) else {}

    merged = dict(stock_map)
    for key, entry in hd_map.items():
        merged[key] = entry

    meta = {
        "pak0": str(pak0) if pak0 else "",
        "hd_pack": str(hd_pak) if hd_pak else "",
        "hd_active": "true" if hd_active else "false",
        "stock_count": str(len(stock_map)),
        "hd_count": str(len(hd_map)),
    }
    return merged, hd_map, meta


def filter_entries(
    catalog: dict[str, TextureEntry], query: str | None, category: str | None
) -> list[TextureEntry]:
    terms = [t.lower() for t in (query or "").split() if t.strip()]
    cat = category.lower().strip("/") if category else None
    out: list[TextureEntry] = []
    for key in sorted(catalog):
        if cat and not (key.startswith(cat + "/") or key == cat):
            continue
        if terms and not all(t in key for t in terms):
            continue
        out.append(catalog[key])
    return out


def read_image_from_entry(entry: TextureEntry) -> "Image.Image":
    if Image is None:
        raise RuntimeError("Pillow (PIL) is required: install pillow or use system python3.")
    with zipfile.ZipFile(entry.archive, "r") as zf:
        raw = zf.read(entry.member)
    img = Image.open(io.BytesIO(raw))
    img.load()
    return img


def compute_image_stats(img: "Image.Image") -> tuple[list[float], bool]:
    rgba = img.convert("RGBA")
    thumb = rgba.resize((32, 32), Image.Resampling.BILINEAR)
    get_data = getattr(thumb, "get_flattened_data", thumb.getdata)
    pixels = list(get_data())
    r = sum(p[0] for p in pixels) / (len(pixels) * 255.0)
    g = sum(p[1] for p in pixels) / (len(pixels) * 255.0)
    b = sum(p[2] for p in pixels) / (len(pixels) * 255.0)
    if "A" in img.getbands():
        alpha_min, _ = rgba.getchannel("A").getextrema()
        has_alpha = alpha_min < 250
    else:
        has_alpha = False
    return [round(r, 4), round(g, 4), round(b, 4)], has_alpha


def cmd_list(args: argparse.Namespace) -> int:
    catalog, _, meta = build_catalog(args.et_dir, args.hd_pack, args.hd)
    matches = filter_entries(catalog, args.query, args.category)
    print(
        f"# pak0={meta['pak0'] or 'MISSING'} hd_pack={meta['hd_pack'] or 'NONE'} "
        f"hd_active={meta['hd_active']} matches={len(matches)}",
        file=sys.stderr,
    )
    shown = matches[: args.limit]
    for entry in shown:
        print(f"{entry.vfs_path}\t[{entry.source}]\t{entry.ext}")
    if len(matches) > len(shown):
        print(f"... ({len(matches) - len(shown)} more; narrow --query or increase --limit)", file=sys.stderr)
    return 0


def cmd_sheet(args: argparse.Namespace) -> int:
    if Image is None:
        print("ERROR: Pillow is required to render contact sheets.", file=sys.stderr)
        return 2
    catalog, _, meta = build_catalog(args.et_dir, args.hd_pack, args.hd)
    matches = filter_entries(catalog, args.query, args.category)[: args.limit]
    if not matches:
        print("No matching textures found.", file=sys.stderr)
        return 1

    cols = max(1, args.cols)
    rows = math.ceil(len(matches) / cols)
    tile = args.tile_size
    label_h = 30
    pad = 8
    sheet_w = cols * (tile + pad) + pad
    sheet_h = rows * (tile + label_h + pad) + pad + 26
    canvas = Image.new("RGB", (sheet_w, sheet_h), (28, 30, 34))
    draw = ImageDraw.Draw(canvas)
    header = (
        f"ETGold Texture Sheet | query='{args.query or '*'}' | "
        f"hd_active={meta['hd_active']} | showing {len(matches)}"
    )
    draw.text((pad, 6), header, fill=(230, 230, 230))

    for idx, entry in enumerate(matches):
        r, c = divmod(idx, cols)
        x = pad + c * (tile + pad)
        y = 26 + pad + r * (tile + label_h + pad)
        try:
            img = read_image_from_entry(entry)
            orig_w, orig_h = img.size
            thumb = ImageOps.fit(img.convert("RGB"), (tile, tile), method=Image.Resampling.BILINEAR)
            canvas.paste(thumb, (x, y))
            dim_tag = f"{orig_w}x{orig_h}"
        except Exception as exc:
            draw.rectangle([x, y, x + tile, y + tile], fill=(90, 30, 30))
            dim_tag = f"ERR:{exc}"
        tag_color = (120, 230, 140) if entry.source == "hd" else (215, 215, 215)
        short = entry.vfs_path.removeprefix("textures/").removeprefix("models/")
        if len(short) > 26:
            short = "..." + short[-23:]
        draw.text((x + 2, y + tile + 2), f"[{entry.source}] {dim_tag}", fill=tag_color)
        draw.text((x + 2, y + tile + 15), short, fill=(235, 235, 235))

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    canvas.save(out)
    print(str(out))
    return 0


def cmd_extract(args: argparse.Namespace) -> int:
    if Image is None:
        print("ERROR: Pillow is required for extract.", file=sys.stderr)
        return 2
    out_dir = Path(args.out_dir).resolve()
    # Safety check: refuse to extract copyrighted game textures inside a git repo
    for parent in [out_dir, *out_dir.parents]:
        if (parent / ".git").exists():
            print(
                f"ERROR: Refusing to extract copyrighted stock/HD textures inside a git repo ({out_dir}). "
                "Use /tmp/etgold-prop-cache/<prop_name> instead.",
                file=sys.stderr,
            )
            return 2

    catalog, _, meta = build_catalog(args.et_dir, args.hd_pack, args.hd)
    out_dir.mkdir(parents=True, exist_ok=True)

    manifest: dict[str, object] = {"meta": meta, "textures": {}}
    textures_dict: dict[str, dict[str, object]] = {}
    missing: list[str] = []

    for raw_key in args.vfs_paths:
        key = raw_key.replace("\\", "/").strip("/").lower()
        for ext in IMAGE_EXTS:
            if key.endswith(ext):
                key = key[: -len(ext)]
                break
        entry = catalog.get(key)
        if entry is None:
            missing.append(key)
            continue
        img = read_image_from_entry(entry)
        avg_srgb, has_alpha = compute_image_stats(img)
        dest = out_dir / (key.replace("/", "__") + ".png")
        img.convert("RGBA" if has_alpha else "RGB").save(dest)
        textures_dict[key] = {
            "vfs_path": key,
            "local_path": str(dest),
            "source": entry.source,
            "width": img.width,
            "height": img.height,
            "avg_srgb": avg_srgb,
            "has_alpha": has_alpha,
        }

    manifest["textures"] = textures_dict
    manifest["missing"] = missing
    if args.manifest:
        mpath = Path(args.manifest)
        mpath.parent.mkdir(parents=True, exist_ok=True)
        mpath.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(manifest, indent=2))
    if missing:
        print(f"WARNING: Missing VFS textures: {', '.join(missing)}", file=sys.stderr)
        return 1
    return 0


def nearest_pot(n: int, lo: int = 64, hi: int = 1024) -> int:
    best = lo
    cur = lo
    while cur <= hi:
        if abs(cur - n) < abs(best - n):
            best = cur
        cur *= 2
    return best


def make_seamless_blend(img: "Image.Image", border_frac: float = 0.2) -> "Image.Image":
    """Simple offset-and-crossfade tileability pass for generated organic/stone textures."""
    w, h = img.size
    shifted = Image.new("RGB", (w, h))
    hw, hh = w // 2, h // 2
    shifted.paste(img.crop((hw, hh, w, h)), (0, 0))
    shifted.paste(img.crop((0, hh, hw, h)), (w - hw, 0))
    shifted.paste(img.crop((hw, 0, w, hh)), (0, h - hh))
    shifted.paste(img.crop((0, 0, hw, hh)), (w - hw, h - hh))

    # Build radial/edge diamond mask so center comes from original and edges from shifted
    mask = Image.new("L", (w, h), 0)
    mp = mask.load()
    bw = max(2, int(w * border_frac))
    bh = max(2, int(h * border_frac))
    for y in range(h):
        dy = min(y, h - 1 - y) / bh
        wy = min(1.0, dy)
        for x in range(w):
            dx = min(x, w - 1 - x) / bw
            wx = min(1.0, dx)
            # 255 in interior (keep original), 0 at border (blend to shifted)
            val = int(max(0.0, min(1.0, wx * wy)) * 255)
            mp[x, y] = val
    return Image.composite(img, shifted, mask)


def generate_normal_and_orm(
    albedo: "Image.Image",
    roughness_base: float,
    metallic_base: float,
    normal_strength: float,
) -> tuple["Image.Image", "Image.Image"]:
    """Synthesize OpenGL tangent-space normal (+Y up, B > 128) and packed glTF ORM (R=AO, G=R, B=M)."""
    w, h = albedo.size
    gray = albedo.convert("L")
    smooth = gray.filter(ImageFilter.GaussianBlur(radius=1.0))
    gp = smooth.load()
    ao_blur = gray.filter(ImageFilter.GaussianBlur(radius=max(2.0, min(w, h) / 64.0)))
    ap = ao_blur.load()

    normal_img = Image.new("RGB", (w, h))
    npix = normal_img.load()
    orm_img = Image.new("RGB", (w, h))
    opix = orm_img.load()

    r_base = max(0.05, min(1.0, roughness_base))
    m_val = int(round(max(0.0, min(1.0, metallic_base)) * 255))

    for y in range(h):
        ym = (y - 1) % h
        yp = (y + 1) % h
        for x in range(w):
            xm = (x - 1) % w
            xp = (x + 1) % w
            # Sobel gradient on normalized luminance [0..1]
            tl = gp[xm, ym] / 255.0
            tc = gp[x, ym] / 255.0
            tr = gp[xp, ym] / 255.0
            ml = gp[xm, y] / 255.0
            mr = gp[xp, y] / 255.0
            bl = gp[xm, yp] / 255.0
            bc = gp[x, yp] / 255.0
            br = gp[xp, yp] / 255.0

            dx = ((tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl)) * normal_strength
            # OpenGL +Y up (top of image is +V in OpenGL, so invert image-Y derivative)
            dy = ((tl + 2.0 * tc + tr) - (bl + 2.0 * bc + br)) * normal_strength
            nx, ny, nz = -dx, -dy, 1.0
            inv = 1.0 / math.sqrt(nx * nx + ny * ny + nz * nz)
            nx, ny, nz = nx * inv, ny * inv, nz * inv
            npix[x, y] = (
                int(round((nx * 0.5 + 0.5) * 255)),
                int(round((ny * 0.5 + 0.5) * 255)),
                max(129, int(round((nz * 0.5 + 0.5) * 255))),
            )

            # Cavity AO + subtle roughness variation driven by surface luminance
            lum = gp[x, y] / 255.0
            local_avg = ap[x, y] / 255.0
            cavity = max(0.0, min(1.0, 0.85 + 0.35 * (lum - local_avg)))
            ao_byte = int(round(max(0.45, min(1.0, cavity)) * 255))
            rough = max(0.08, min(0.98, r_base + (0.5 - lum) * 0.16))
            opix[x, y] = (ao_byte, int(round(rough * 255)), m_val)

    return normal_img, orm_img


def cmd_generate_pbr(args: argparse.Namespace) -> int:
    if Image is None:
        print("ERROR: Pillow is required for generate-pbr.", file=sys.stderr)
        return 2
    src = Path(args.albedo)
    if not src.is_file():
        print(f"ERROR: Source albedo not found: {src}", file=sys.stderr)
        return 2
    img = Image.open(src)
    img.load()
    has_alpha = "A" in img.getbands()
    target_w = args.size if args.size else nearest_pot(img.width)
    target_h = args.size if args.size else nearest_pot(img.height)

    rgb = img.convert("RGB").resize((target_w, target_h), Image.Resampling.LANCZOS)
    if args.seamless:
        rgb = make_seamless_blend(rgb)

    if has_alpha:
        alpha = img.getchannel("A").resize((target_w, target_h), Image.Resampling.LANCZOS)
        albedo_out = rgb.convert("RGBA")
        albedo_out.putalpha(alpha)
    else:
        albedo_out = rgb

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    stem = src.stem
    if stem.endswith("_albedo"):
        base = stem[: -len("_albedo")]
    else:
        base = stem

    albedo_path = out_dir / f"{base}_albedo.png"
    normal_path = out_dir / f"{base}_n.png"
    orm_path = out_dir / f"{base}_orm.png"

    albedo_out.save(albedo_path)
    normal_img, orm_img = generate_normal_and_orm(
        rgb, args.roughness, args.metallic, args.normal_strength
    )
    normal_img.save(normal_path)
    orm_img.save(orm_path)

    print(
        json.dumps(
            {
                "albedo": str(albedo_path),
                "normal": str(normal_path),
                "orm": str(orm_path),
                "size": [target_w, target_h],
                "has_alpha": has_alpha,
            },
            indent=2,
        )
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="ETGold W:ET & HD texture catalog + PBR helper")
    sub = p.add_subparsers(dest="cmd", required=True)

    def add_source_flags(sp: argparse.ArgumentParser) -> None:
        sp.add_argument("--et-dir", help="Path to ET directory containing etmain/pak0.pk3")
        sp.add_argument("--hd-pack", help="Explicit path to z_etgold_hd_v1.pk3")
        sp.add_argument(
            "--hd",
            choices=("auto", "on", "off"),
            default="auto",
            help="HD pack usage: auto (honors enabled marker), on, or off",
        )

    sp_list = sub.add_parser("list", help="Search stock/HD VFS texture paths")
    add_source_flags(sp_list)
    sp_list.add_argument("--query", help="Space-separated search terms")
    sp_list.add_argument("--category", help="VFS prefix filter (e.g. textures/props)")
    sp_list.add_argument("--limit", type=int, default=60)
    sp_list.set_defaults(func=cmd_list)

    sp_sheet = sub.add_parser("sheet", help="Render labelled visual contact sheet to PNG")
    add_source_flags(sp_sheet)
    sp_sheet.add_argument("--query", help="Space-separated search terms")
    sp_sheet.add_argument("--category", help="VFS prefix filter")
    sp_sheet.add_argument("--limit", type=int, default=24)
    sp_sheet.add_argument("--cols", type=int, default=6)
    sp_sheet.add_argument("--tile-size", type=int, default=160)
    sp_sheet.add_argument("--out", required=True, help="Output PNG path (use /tmp/...)")
    sp_sheet.set_defaults(func=cmd_sheet)

    sp_ext = sub.add_parser("extract", help="Extract read-only preview textures into /tmp")
    add_source_flags(sp_ext)
    sp_ext.add_argument("vfs_paths", nargs="+", help="Extensionless VFS paths")
    sp_ext.add_argument("--out-dir", required=True, help="Temp output dir (outside git repo)")
    sp_ext.add_argument("--manifest", help="Optional JSON manifest output path")
    sp_ext.set_defaults(func=cmd_extract)

    sp_pbr = sub.add_parser("generate-pbr", help="Resize original albedo to POT and derive _n & _orm")
    sp_pbr.add_argument("albedo", help="Path to 100% original albedo image")
    sp_pbr.add_argument("--out-dir", required=True, help="Destination prop textures/ directory")
    sp_pbr.add_argument("--size", type=int, help="Force square POT size (e.g. 256, 512, 1024)")
    sp_pbr.add_argument("--roughness", type=float, default=0.85)
    sp_pbr.add_argument("--metallic", type=float, default=0.0)
    sp_pbr.add_argument("--normal-strength", type=float, default=1.4)
    sp_pbr.add_argument("--seamless", action="store_true", help="Apply tileable offset-blend pass")
    sp_pbr.set_defaults(func=cmd_generate_pbr)

    return p


def main(argv: Iterable[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main())
