"""Select stock textures and prepare HD rebuild manifest entries."""

from __future__ import annotations

import io
import sys
import zipfile
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

import audit_map_coverage as amc
import build_hd_pbr_pack as pipe
from rebuild_images import pre_condition_stock, prepare_subtile_pre_ai_images

IMAGE_EXTS = (".jpg", ".jpeg", ".tga", ".png")
STOCK_MAPS = ("battery", "oasis", "goldrush", "radar", "fueldump", "railgun")

# Tokens that should NOT be sent through generative AI remastering (particles, additive glows,
# 2D HUD/UI, skyboxes, clip/common shaders, detail noise maps).
SKIP_SUBSTRS = (
    "textures/common/",
    "textures/skies/",
    "textures/sfx/",
    "textures/liquids",
    "textures/effects/",
    "textures/lights/",
    "textures/detail_sd/",
    "gfx/",
    "ui/",
    "icons/",
    "sprites/",
    "fonts/",
    "hud_",
    "crosshair",
    "flare",
    "corona",
    "spark",
    "flame",
    "envmap",
    ".blend",
    "blendn",
    "glow",
)

# Paths under models/ that are genuinely 3D world/character/equipment textures and must NEVER
# be caught by particle/HUD substring filters.
NEVER_SKIP_PREFIXES = (
    "models/multiplayer/smokebomb/",
    "models/multiplayer/smokegrenade/",
    "models/players/hud/",
)

FOLIAGE_MAPOBJECT_TOKENS = (
    "plants_sd/",
    "/tree/",
    "tree_",
    "trees_sd/",
)

HERO_ATLAS_PROMPT_HINTS: dict[str, str] = {
    "models/mapobjects/blitz_sd/blitz_sd": (
        "multi-material WWII German Opel Blitz military truck UV atlas: weathered dark matte painted "
        "steel cab/hood/fenders with subtle rivets and chipped paint, heavy woven olive-khaki military "
        "canvas tarp roof with realistic fine cloth weave and natural folds, weathered rough-sawn wooden "
        "cargo bed planks with wood grain, vulcanized rubber tire treads and stamped steel wheel rim, "
        "and glass headlight lens"
    ),
    "models/mapobjects/blitz_sd/blitz_sd_interior02": (
        "multi-material WWII military truck interior UV atlas: olive-drab woven canvas interior lining "
        "with stitched seams and folds, dark worn painted steel roof bows, and weathered wooden cargo planks"
    ),
    "models/mapobjects/cab_sd/part1": (
        "WWII armored railway locomotive UV atlas: weathered dark painted steel armor plates with rivets, "
        "weld seams, chipped paint, soot, subtle oil streaks, and mechanical iron fittings"
    ),
    "models/mapobjects/cab_sd/part2": (
        "WWII armored railway locomotive UV atlas: dark painted heavy steel hull panels, bolted hatches, "
        "exhaust grime, worn metal edges, and industrial machinery vents"
    ),
    "models/mapobjects/cab_sd/trailer": (
        "WWII railway flatcar & gun carriage UV atlas: weathered dark steel structural beams, rivets, "
        "chipped military paint, rust flecks, and rough-sawn weathered wooden decking planks"
    ),
    "models/mapobjects/pak75_sd/pak75": (
        "WWII PaK 75 anti-tank gun UV atlas: matte painted military ordnance steel gun shield and barrel "
        "with rivets, weld seams, chipped paint wear, mechanical breech bolts, and rubber tire treads"
    ),
    "models/mapobjects/portable_radar_sd/portable_radar_sd": (
        "WWII military radar & radio equipment UV atlas: matte olive-drab painted steel casing, riveted "
        "panels, brushed metal dials and mesh vents, and weathered stencil markings"
    ),
    "models/mapobjects/pump_sd/bottom": (
        "WWII industrial water pump machinery UV atlas: weathered cast iron and painted steel housing, "
        "bolted pipe flanges, subtle rust, oil grime, and worn metal fittings"
    ),
    "models/mapobjects/radios_sd/crate": (
        "WWII military supply crate and field radio UV atlas: weathered rough-sawn wooden crate planks "
        "with wood grain, nailed battens, stenciled markings, and dark painted metal latches"
    ),
    "models/mapobjects/rocks_sd/rock_snow_big": (
        "natural rough alpine granite rock boulder UV atlas with crisp crystalline mineral grain, "
        "fractured strata cracks, and dusted snow patches"
    ),
    "models/mapobjects/tanks_sd/churchill_flat": (
        "WWII British Churchill heavy tank UV atlas: matte olive painted rolled steel armor plates, "
        "rivets, weld beads, chipped paint, mud and dust weathering, dark steel tracks, and stowed gear"
    ),
    "models/mapobjects/tanks_sd/churchill_flat_oasis": (
        "WWII desert British Churchill tank UV atlas: sun-faded sand-tan matte painted steel armor plates, "
        "rivets, weld seams, chipped primer, desert sand dust in crevices, and dark worn steel tracks"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_additions_desert": (
        "WWII desert Jagdpanther tank stowage & exterior fittings UV atlas: sand-tan painted steel tools, "
        "spare track links, tow cables, exhaust shrouds, wooden tool handles, and desert dust wear"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_additions_temperate": (
        "WWII Jagdpanther tank stowage & exterior fittings UV atlas: matte military painted steel tools, "
        "spare track links, braided steel tow cables, exhaust shrouds, and weathered wood handles"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_full": (
        "WWII desert Jagdpanther tank destroyer UV atlas: matte desert-tan and olive camouflage painted "
        "rolled steel armor plates, weld beads, bolt heads, chipped paint wear, and heavy steel tracks"
    ),
    "models/mapobjects/tanks_sd/jagdpanther_full_temperate": (
        "WWII temperate Jagdpanther tank destroyer UV atlas: matte military camouflaged rolled steel armor "
        "plates, weld seams, bolt heads, mud grime, chipped paint edges, and dark steel tracks"
    ),
}

# Per-quadrant spatial material hints for 2x2 hero atlases where each quadrant holds different materials.
HERO_SUBTILE_HINTS: dict[str, dict[str, str]] = {
    "models/mapobjects/blitz_sd/blitz_sd": {
        "0_0": "TOP-LEFT quadrant of Opel Blitz UV atlas: dark matte painted steel cab roof, door panel, window frame, and louver vent — render realistic fine painted metal grain, subtle panel seams, and gentle micro-wear (no burlap/cloth).",
        "1_0": "TOP-RIGHT quadrant of Opel Blitz UV atlas: vulcanized rubber truck tire sidewall with molded tread and stamped painted steel wheel rim, plus dark painted steel hood/side panels with fine rivets and scratches.",
        "0_1": "BOTTOM-LEFT quadrant of Opel Blitz UV atlas: stamped dark steel radiator grille bars, round glass headlight lens with reflector facets, dark painted bumper/trim strips, and rubber tire tread band.",
        "1_1": "BOTTOM-RIGHT quadrant of Opel Blitz UV atlas: heavy woven olive-khaki military canvas tarp roof with realistic fine textile cloth weave, stitched seams, and crisp natural fabric folds (matte cloth, NOT metal), plus weathered rough-sawn wooden cargo bed planks with natural wood grain at the bottom.",
    },
}


def is_skipped_stem(stem: str) -> bool:
    s = stem.lower()
    if s.startswith(NEVER_SKIP_PREFIXES):
        return False
    if "smoke" in s:
        return True
    return any(tok in s for tok in SKIP_SUBSTRS)


def is_hero_2k_atlas(stem: str, sw: int, sh: int) -> bool:
    s = stem.lower()
    if max(sw, sh) >= 1024:
        return True
    if s.startswith("models/mapobjects/") and max(sw, sh) >= 512:
        if not any(tok in s for tok in FOLIAGE_MAPOBJECT_TOKENS):
            return True
    return False


def compute_subtile_boxes(tw: int, th: int, is_hero: bool, is_tiling: bool) -> list[dict[str, Any]]:
    """Computes overlapping 1:1 square sub-tile boxes (in target pixel coords) for 2K hero atlases
    and 2:1 / 1:2 non-tiling UV atlases so every sub-tile gets full 1024x1024 AI resolution with
    generous cosine-feathered overlap and zero aspect distortion."""
    boxes: list[dict[str, Any]] = []
    if is_hero and tw >= 2048 and th >= 2048:
        # 2x2 overlapping square quadrants (1152x1152 each on 2048x2048 -> 256px interior overlap)
        tile_sz = int(round(tw * 0.5625))  # 1152 for 2048
        xs = [0, tw - tile_sz]
        ys = [0, th - tile_sz]
        for gy, y0 in enumerate(ys):
            for gx, x0 in enumerate(xs):
                boxes.append({"id": f"{gx}_{gy}", "box": [x0, y0, x0 + tile_sz, y0 + tile_sz]})
        return boxes
    if not is_tiling and tw == 2 * th and th >= 512:
        # 2:1 horizontal UV atlas (e.g. 2048x1024 or 1024x512): 3 overlapping 1:1 square tiles
        tile_sz = th
        for gx, x0 in enumerate((0, th // 2, tw - tile_sz)):
            boxes.append({"id": f"{gx}_0", "box": [x0, 0, x0 + tile_sz, tile_sz]})
        return boxes
    if not is_tiling and th == 2 * tw and tw >= 512:
        # 1:2 vertical UV atlas (e.g. 1024x2048 or 512x1024): 3 overlapping 1:1 square tiles
        tile_sz = tw
        for gy, y0 in enumerate((0, tw // 2, th - tile_sz)):
            boxes.append({"id": f"0_{gy}", "box": [0, y0, tile_sz, y0 + tile_sz]})
        return boxes
    return boxes

# Prefixes that are UV-mapped objects/doors/trims/props (never wrap-padded as seamless tiles).
NON_TILING_HINTS = (
    "models/",
    "textures/props",
    "textures/doors",
    "textures/egypt_door",
    "textures/egypt_props",
    "textures/egypt_windows",
    "textures/egypt_trim",
    "textures/xlab_props",
    "textures/alpha/",
    "textures/chat/",
    "textures/chateau/",
    "textures/signs",
    "window",
    "door",
    "crate",
    "box_",
    "barrel",
    "sign",
    "poster",
    "trim",
    "ladder",
    "grate",
    "fence",
    "carpet",
    "panel",
    "switch",
    "gauge",
    "meter",
    "clock",
    "book",
    "bed",
    "pillow",
)


def is_tiling_texture(stem: str, has_alpha: bool) -> bool:
    if has_alpha:
        return False
    low = stem.lower()
    return not any(tok in low for tok in NON_TILING_HINTS)


def build_remaster_prompt(
    stem: str,
    profile: pipe.MaterialProfile,
    tile_pack: tuple[int, int],
    has_alpha: bool,
    is_tiling: bool,
    subtile_id: str | None = None,
) -> str:
    nx, ny = tile_pack
    mat_hint = HERO_ATLAS_PROMPT_HINTS.get(stem.lower(), profile.prompt_hint)
    subtile_note = ""
    if subtile_id is not None:
        specific = HERO_SUBTILE_HINTS.get(stem.lower(), {}).get(subtile_id)
        if specific:
            subtile_note = f" SUB-TILE FOCUS: {specific}"
        else:
            subtile_note = (
                " This image is a cropped 1:1 square sub-tile of a larger 2K UV atlas; preserve exact "
                "pixel alignment up to all 4 edges with zero borders so overlapping tiles stitch seamlessly."
            )
    layout_note = (
        f"The input image contains a {nx}x{ny} repeated grid of the exact same texture strip/panel; "
        f"preserve every single repeated tile in its exact {nx}x{ny} grid alignment."
        if (nx > 1 or ny > 1)
        else "Keep the EXACT 1:1 orthographic flat UV layout, proportions, and pixel alignment of every feature."
    )
    tiling_note = (
        "Seamless edge-to-edge tiling game texture with zero visible borders or seams."
        if is_tiling
        else "Flat edge-to-edge orthographic UV texture filling the entire frame with no borders or margins."
    )
    alpha_note = (
        " This texture uses an alpha cutout mask in-game; keep clean, crisp edges around solid silhouettes "
        "and keep background fill colors solid and consistent with the input."
        if has_alpha
        else ""
    )
    return (
        f"Upscale and enhance the attached low-resolution UV texture into a modern, ultra-crisp, "
        f"photorealistic high-resolution (1024x1024, 1:1 square) flat orthographic PBR diffuse albedo texture. "
        f"Material feel: {mat_hint}.{subtile_note} "
        f"{layout_note} {tiling_note}{alpha_note} "
        f"STRICT COLOR & LIGHTING LOCK: preserve the EXACT original color palette, value/darkness, hue, "
        f"and exact scuff/stain/seam positions of the input. Do NOT brighten or darken the image, do NOT shift hue, "
        f"do NOT add dramatic directional lighting, spotlights, vignettes, or extra cast shadows. "
        f"Synthesize sharp, modern photorealistic high-frequency and mid-frequency physical surface detail "
        f"(fine woven cloth fibers, natural wood grain, painted metal micro-scratches, chipped paint, crisp rivets, "
        f"vulcanized rubber tread, mortar grit) accurately matching each distinct material region in the input."
    )


def index_stock_images(zp: zipfile.ZipFile) -> dict[str, str]:
    return {amc.stem_of(n): n for n in zp.namelist() if n.lower().endswith(IMAGE_EXTS)}


def scan_stock_map_usage(
    zp: zipfile.ZipFile,
    pak_imgs: dict[str, str],
    cc0_stems: set[str],
) -> dict[str, list[str]]:
    low = {n.lower(): n for n in zp.namelist()}
    shader_to_tex = amc.parse_shader_map_refs(zp)
    map_usage: dict[str, list[str]] = {}
    for mname in STOCK_MAPS:
        bsp_ent = low.get(f"maps/{mname}.bsp")
        if not bsp_ent:
            continue
        shs, mds, skins = amc.parse_bsp_references(zp.read(bsp_ent))
        script_ent = low.get(f"maps/{mname}.script")
        if script_ent:
            sc_mds, sc_skins = amc.parse_script_references(
                zp.read(script_ent).decode("latin1", errors="ignore")
            )
            mds |= sc_mds
            skins |= sc_skins
        for mp in mds:
            if mp in low:
                shs |= amc.parse_md3_or_mdc_shaders(zp.read(low[mp]))
        for sp in skins:
            if sp in low:
                shs |= amc.parse_skin_shaders(zp.read(low[sp]).decode("latin1", errors="ignore"))
        expanded: set[str] = set()
        for s in shs:
            expanded.add(s)
            expanded |= shader_to_tex.get(s, set())
        for t in expanded:
            if t in pak_imgs and t not in cc0_stems:
                map_usage.setdefault(t, []).append(mname)
    return map_usage


def build_manifest_item(
    work_dir: Path,
    stem: str,
    pak_entry: str,
    raw_bytes: bytes,
    tier: int,
    maps: list[str],
    max_dim: int,
    overwrite_pre_ai: bool = False,
) -> dict[str, Any] | None:
    stock_dir = work_dir / "stock"
    pre_ai_dir = work_dir / "pre_ai"
    is_jpeg = pak_entry.lower().endswith((".jpg", ".jpeg"))
    try:
        im = Image.open(io.BytesIO(raw_bytes)).convert("RGBA")
    except Exception as exc:
        print(f"WARN: skipping unreadable {pak_entry}: {exc}", file=sys.stderr)
        return None

    sw, sh = im.size
    stock_rgba = np.asarray(im, dtype=np.uint8)
    has_alpha = bool((stock_rgba[..., 3] < 250).any() and (stock_rgba[..., 3] > 12).any())
    tiling = is_tiling_texture(stem, has_alpha)
    hero_2k = is_hero_2k_atlas(stem, sw, sh)
    item_max_dim = max(max_dim, 2048) if hero_2k else max_dim

    # Preserve exact stock aspect ratio up to item_max_dim (avoid blowing up <=16px strips/cubemaps).
    if max(sw, sh) <= 16:
        eff_scale = min(4.0, item_max_dim / max(1, max(sw, sh)))
    else:
        eff_scale = item_max_dim / max(1, max(sw, sh))
    tw = pipe.nearest_pot(int(round(sw * eff_scale)), item_max_dim)
    th = pipe.nearest_pot(int(round(sh * eff_scale)), item_max_dim)
    profile, pbr_eligible = pipe.classify_texture(stem)

    # Save lossless stock PNG for deterministic reference
    stock_out = stock_dir / f"{stem}.png"
    if not stock_out.is_file():
        stock_out.parent.mkdir(parents=True, exist_ok=True)
        im.save(stock_out, compress_level=4)

    subtile_boxes = compute_subtile_boxes(tw, th, is_hero=hero_2k, is_tiling=tiling)
    subtiles: list[dict[str, Any]] = []
    if subtile_boxes:
        subtiles = prepare_subtile_pre_ai_images(
            stock_rgba=stock_rgba,
            is_jpeg=is_jpeg,
            has_alpha=has_alpha,
            tw=tw,
            th=th,
            subtile_boxes=subtile_boxes,
            out_dir=pre_ai_dir,
            stem=stem,
            overwrite=overwrite_pre_ai,
        )
        for st in subtiles:
            st["prompt"] = build_remaster_prompt(
                stem, profile, (1, 1), has_alpha, tiling, subtile_id=st["id"]
            )

    pre_out = pre_ai_dir / f"{stem}.png"
    pre_sq, tile_pack, wrap_pad = pre_condition_stock(
        stock_rgba=stock_rgba,
        is_jpeg=is_jpeg,
        has_alpha=has_alpha,
        is_tiling=tiling,
    )
    if not pre_out.is_file() or overwrite_pre_ai:
        pre_out.parent.mkdir(parents=True, exist_ok=True)
        Image.fromarray(pre_sq, "RGB").save(pre_out, compress_level=4)

    prompt = build_remaster_prompt(stem, profile, (1, 1) if subtiles else tile_pack, has_alpha, tiling)
    rec: dict[str, Any] = {
        "stem": stem,
        "pak0_entry": pak_entry,
        "tier": tier,
        "maps": sorted(set(maps)),
        "stock_size": [sw, sh],
        "target_size": [tw, th],
        "pre_ai_size": [int(pre_sq.shape[1]), int(pre_sq.shape[0])],
        "tile_pack": [1, 1] if subtiles else [int(tile_pack[0]), int(tile_pack[1])],
        "wrap_pad_px": 0 if subtiles else int(wrap_pad),
        "is_jpeg": is_jpeg,
        "has_alpha": has_alpha,
        "is_tiling": tiling,
        "is_hero_2k": hero_2k,
        "material_class": profile.name,
        "pbr_eligible": pbr_eligible,
        "stock_path": str(stock_out),
        "pre_ai_path": str(pre_out),
        "prompt": prompt,
    }
    if subtiles:
        rec["subtiles"] = subtiles
    return rec
