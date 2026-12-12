"""Classification rules, hero 2K atlas metadata, tiling heuristics, and prompt templates."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    import build_hd_pbr_pack as pipe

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

# Multi-material hero vehicle & large prop UV atlases that require 2K (2048px) target resolution
# and overlapping square sub-tile generation so large surfaces (e.g. truck canvas roof, tank hull)
# have crisp close-range texel density and accurate per-region materials.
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
        "0_0": (
            "TOP-LEFT quadrant of Opel Blitz UV atlas: dark matte painted steel cab roof, door panel, "
            "window frame, and louver vent — render realistic fine painted metal grain, subtle panel seams, "
            "and gentle micro-wear (no burlap/cloth)."
        ),
        "1_0": (
            "TOP-RIGHT quadrant of Opel Blitz UV atlas: vulcanized rubber truck tire sidewall with molded "
            "tread and stamped painted steel wheel rim, plus dark painted steel hood/side panels with fine "
            "rivets and scratches."
        ),
        "0_1": (
            "BOTTOM-LEFT quadrant of Opel Blitz UV atlas: stamped dark steel radiator grille bars, round "
            "glass headlight lens with reflector facets, dark painted bumper/trim strips, and rubber tire "
            "tread band."
        ),
        "1_1": (
            "BOTTOM-RIGHT quadrant of Opel Blitz UV atlas: heavy woven olive-khaki military canvas tarp "
            "roof with realistic fine textile cloth weave, stitched seams, and crisp natural fabric folds "
            "(matte cloth, NOT metal), plus weathered rough-sawn wooden cargo bed planks with natural wood "
            "grain at the bottom."
        ),
    },
}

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


def is_skipped_stem(stem: str) -> bool:
    s = stem.lower()
    if any(s.startswith(p) for p in NEVER_SKIP_PREFIXES):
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


def compute_tile_pack(w: int, h: int) -> tuple[int, int]:
    """Computes integer repeat counts `(nx, ny)` that pack a non-square texture cleanly into a
    1:1 square canvas (zero aspect distortion for square AI image generators)."""
    if w == h:
        return (1, 1)
    if w < h:
        nx = max(1, min(8, int(round(h / max(1, w)))))
        return (nx, 1)
    ny = max(1, min(8, int(round(w / max(1, h)))))
    return (1, ny)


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
