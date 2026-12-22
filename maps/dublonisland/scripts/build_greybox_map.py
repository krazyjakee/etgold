#!/usr/bin/env python3
"""Generate the Phase 0 playable greybox TrenchBroom .map for Dublon Island.

All coordinates strictly follow maps/dublonisland/COORDINATES.md (360-degree
circumnavigable Pacific island inside [-20500, +20500] surrounded by open sea).
Ground heights are sampled from the authored heightfield tiles when available.
"""

from __future__ import annotations

import math
from pathlib import Path
from typing import Iterable

import set_dressing
from town import SHOPS, Shop
from tunnel_portals import CELL, LARGE, PORTALS, Portal

ROOT = Path(__file__).resolve().parent.parent
OUT_MAP = ROOT / "maps" / "dublonisland.map"

# Stock pak0.pk3 shaders (referenced strictly by VFS path via allow_stock_paths)
TEX_CONCRETE = "textures/miltary_wall/concrete_m01"
TEX_CONCRETE_ALT = "textures/assault_rock/concrete_m02"
TEX_STONE = "textures/castle_wall/castle_c17"
TEX_BASALT = "textures/dublonisland/volcanic_basalt_albedo"
TEX_TOWN = "textures/town_wall/town_c38a"
TEX_METAL = "textures/metal_misc/ametal_m01"
TEX_METAL_DARK = "textures/factory_sd/metal_wall1"
TEX_WOOD = "textures/wood/wood_m02"
TEX_PLANK = "textures/town_wood/wood_c08"
TEX_RUBBLE = "textures/rubble/debri_m01"
TEX_SANDBAG = "textures/props/bags_m01"
TEX_WATER = "textures/liquids_sd/siwa_water"
TEX_TRIGGER = "textures/common/trigger"
TEX_TEAK = "textures/wood/wood_m13"
TEX_BOARDS = "textures/town_wood/wood_c01"
TEX_TIN = "textures/miltary_wall/mroof_m01a"
TEX_RUST = "textures/metal_misc/metal_m06"
TEX_LIME = "textures/egypt_walls_sd/stucco01"
TEX_MOSS = "textures/dublonisland/tropical_jungle_albedo"
TEX_ORIGIN = "textures/common/origin"
TEX_CLIP = "textures/common/clip"
TEX_LADDER = "textures/common/ladder"


def fmt(v: float) -> str:
    iv = round(v)
    if abs(v - iv) < 1e-4:
        return str(iv)
    return f"{v:.2f}"


def box_brush(
    x0: float,
    y0: float,
    z0: float,
    x1: float,
    y1: float,
    z1: float,
    tex: str = TEX_CONCRETE,
    top_tex: str | None = None,
    bottom_tex: str | None = None,
    top_plane: tuple[float, float, float] | None = None,
    top_uv: str = "0 0 0 1 1",
    side_slope: tuple[float, float] | None = None,
    side_uv: str = "0 0 0 1 1",
) -> str:
    """Set the top by SW, NW and SE heights. A second west/east slope can bevel one side."""
    x0, x1 = min(x0, x1), max(x0, x1)
    y0, y1 = min(y0, y1), max(y0, y1)
    z0, z1 = min(z0, z1), max(z0, z1)
    tt = top_tex or tex
    bt = (bottom_tex or tex) if tex not in (TEX_TRIGGER, TEX_ORIGIN, TEX_CLIP, TEX_LADDER, TEX_WATER) else tex
    if tex in (TEX_TRIGGER, TEX_ORIGIN, TEX_CLIP, TEX_LADDER, TEX_WATER):
        tt = tex
    fx0, fy0, fz0 = fmt(x0), fmt(y0), fmt(z0)
    fx1, fy1, fz1 = fmt(x1), fmt(y1), fmt(z1)
    sw, nw, se = map(fmt, top_plane or (z1, z1, z1))
    planes = [
        f"( {fx0} {fy0} {fz0} ) ( {fx0} {fy1} {fz0} ) ( {fx0} {fy0} {fz1} ) {tex} {side_uv}",
        f"( {fx1} {fy0} {fz0} ) ( {fx1} {fy0} {fz1} ) ( {fx1} {fy1} {fz0} ) {tex} {side_uv}",
        f"( {fx0} {fy0} {fz0} ) ( {fx0} {fy0} {fz1} ) ( {fx1} {fy0} {fz0} ) {tex} {side_uv}",
        f"( {fx0} {fy1} {fz0} ) ( {fx1} {fy1} {fz0} ) ( {fx0} {fy1} {fz1} ) {tex} {side_uv}",
        f"( {fx0} {fy0} {fz0} ) ( {fx1} {fy0} {fz0} ) ( {fx0} {fy1} {fz0} ) {bt} 0 0 0 1 1",
        f"( {fx0} {fy0} {sw} ) ( {fx0} {fy1} {nw} ) ( {fx1} {fy0} {se} ) {tt} {top_uv}",
    ]
    if side_slope is not None:
        west, east = map(fmt, side_slope)
        planes.append(
            f"( {fx0} {fy0} {west} ) ( {fx0} {fy1} {west} ) ( {fx1} {fy0} {east} ) {tt} {top_uv}"
        )
    return "{\n" + "\n".join(planes) + "\n}"


def ramp_south_brush(
    x0: float,
    x1: float,
    y_south: float,
    y_north: float,
    z_south: float,
    z_north: float,
    thickness: float = 32.0,
    tex: str = TEX_CONCRETE,
) -> str:
    """Create a sloped ramp brush rising from (y_south, z_south) up to (y_north, z_north)."""
    x0, x1 = min(x0, x1), max(x0, x1)
    z_bot = min(z_south, z_north) - thickness
    fx0, fx1 = fmt(x0), fmt(x1)
    fys, fyn = fmt(y_south), fmt(y_north)
    fzs, fzn, fzb = fmt(z_south), fmt(z_north), fmt(z_bot)
    # Top sloped plane outward normal points (+Z, -Y):
    # p1=(x0, y_south, z_south), p2=(x0, y_north, z_north), p3=(x1, y_south, z_south)
    # (p2-p1) x (p3-p1) = (0, dy, dz) x (dx, 0, 0) = (0, dz*dx, -dy*dx) -> invert p2/p3!
    # Wait: in Quake 3 plane normal = (p1 - p2) x (p3 - p2) or (p2 - p1) x (p3 - p1) with CW = outward:
    # Check flat +Z plane from box_brush: (x0,y0,z1) (x0,y1,z1) (x1,y0,z1)
    # p1=(0,0,z), p2=(0,1,z), p3=(1,0,z) => (p3-p1)x(p2-p1) = (1,0,0)x(0,1,0) = (0,0,+1) (outward +Z!)
    # So for top sloped face: p1=(x0,ys,zs), p2=(x0,yn,zn), p3=(x1,ys,zs):
    # (p3-p1)x(p2-p1) = (dx,0,0) x (0,dy,dz) = (0, -dx*dz, +dx*dy) -> outward (+Z, -Y)! Exact!
    planes = [
        f"( {fx0} {fys} {fzb} ) ( {fx0} {fyn} {fzb} ) ( {fx0} {fys} {fzn} ) {tex} 0 0 0 1 1",
        f"( {fx1} {fys} {fzb} ) ( {fx1} {fys} {fzn} ) ( {fx1} {fyn} {fzb} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fys} {fzb} ) ( {fx0} {fys} {fzn} ) ( {fx1} {fys} {fzb} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fyn} {fzb} ) ( {fx1} {fyn} {fzb} ) ( {fx0} {fyn} {fzn} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fys} {fzb} ) ( {fx1} {fys} {fzb} ) ( {fx0} {fyn} {fzb} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fys} {fzs} ) ( {fx0} {fyn} {fzn} ) ( {fx1} {fys} {fzs} ) {tex} 0 0 0 1 1",
    ]
    return "{\n" + "\n".join(planes) + "\n}"


def entity_block(props: dict[str, object], brushes: Iterable[str] = (), comment: str = "") -> str:
    lines: list[str] = []
    if comment:
        lines.append(f"// {comment}")
    lines.append("{")
    for k, v in props.items():
        lines.append(f'"{k}" "{v}"')
    for b in brushes:
        lines.append(b)
    lines.append("}")
    return "\n".join(lines)


def stairs_brushes_x(
    x_start: float,
    x_end: float,
    y0: float,
    y1: float,
    z_start: float,
    z_end: float,
    steps: int,
    tex: str = TEX_CONCRETE,
    inset_y: float = 0.0,
    uv: str = "0 0 0 1 1",
) -> list[str]:
    """Walkable staircase rising or descending from (x_start, z_start) to (x_end, z_end)."""
    out: list[str] = []
    dx = (x_end - x_start) / steps
    dz = (z_end - z_start) / steps
    # Sit cleanly on the lower floor (`min(z_start, z_end)`) so step sides never overlap tunnel
    # floor slabs; use `inset_y = 1.0` inside enclosed stair tubes so step flanks never Z-fight walls.
    z_base = min(z_start, z_end)
    sy0 = min(y0, y1) + inset_y
    sy1 = max(y0, y1) - inset_y
    for i in range(steps):
        sx0 = x_start + i * dx
        sx1 = x_start + (i + 1) * dx
        sz1 = z_start + (i + 1) * dz if dz >= 0 else z_start + i * dz
        if sz1 <= z_base + 0.5:
            continue
        out.append(box_brush(sx0, sy0, z_base, sx1, sy1, sz1, tex, top_uv=uv, side_uv=uv))
    return out


def pier_ladder_brushes(
    x: float,
    y: float,
    normal_axis: str,
    normal_sign: int,
    z_bot: float,
    z_top: float,
    width: float = 40.0,
) -> list[str]:
    """Visual steel side ladder + SURF_LADDER climb volume mounted flush to a pier edge,
    extending below waterline (`z_bot = -24`) up to `z_top` (deck top) so swimmers can climb up."""
    out: list[str] = []
    hw = width * 0.5
    s = float(normal_sign)
    if normal_axis == "x":
        # Mounted on face at `x`, protruding outward along `normal_sign * +X`
        rx0, rx1 = (x, x + 5.0) if s > 0 else (x - 5.0, x)
        cx0, cx1 = (x, x + 10.0) if s > 0 else (x - 10.0, x)
        for sy in (-hw, hw - 4.0):
            out.append(box_brush(rx0, y + sy, z_bot, rx1, y + sy + 4.0, z_top, TEX_METAL_DARK))
        z = z_bot + 10.0
        while z <= z_top - 6.0:
            out.append(box_brush(rx0, y - hw + 4.0, z, rx1, y + hw - 4.0, z + 3.0, TEX_METAL_DARK))
            z += 14.0
        out.append(box_brush(cx0, y - hw - 4.0, z_bot, cx1, y + hw + 4.0, z_top, TEX_LADDER))
    else:
        # Mounted on face at `y`, protruding outward along `normal_sign * +Y`
        ry0, ry1 = (y, y + 5.0) if s > 0 else (y - 5.0, y)
        cy0, cy1 = (y, y + 10.0) if s > 0 else (y - 10.0, y)
        for sx in (-hw, hw - 4.0):
            out.append(box_brush(x + sx, ry0, z_bot, x + sx + 4.0, ry1, z_top, TEX_METAL_DARK))
        z = z_bot + 10.0
        while z <= z_top - 6.0:
            out.append(box_brush(x - hw + 4.0, ry0, z, x + hw - 4.0, ry1, z + 3.0, TEX_METAL_DARK))
            z += 14.0
        out.append(box_brush(x - hw - 4.0, cy0, z_bot, x + hw + 4.0, cy1, z_top, TEX_LADDER))
    return out


def lean_to(cx, cy, z, width, depth, roof=TEX_TIN):
    """Open-sided rain shelter. Leave the centre clear under the eaves."""
    x0, x1 = cx - width / 2, cx + width / 2
    y0, y1 = cy - depth / 2, cy + depth / 2
    out = [box_brush(x0 - 12, y0 - 12, z + 120, x1 + 12, y1 + 12, z + 146,
                     roof, top_plane=(z + 128, z + 146, z + 128))]
    for y in (y0, y1):
        for x in (x0, x1):
            out.append(box_brush(x - 5, y - 5, z - 4, x + 5, y + 5, z + 112, TEX_TEAK))
        out.append(box_brush(x0 - 8, y - 6, z + 112, x1 + 8, y + 6, z + 120, TEX_WOOD))
    return out


def pier_brushes(cx, cy, sx, sy, deck_z, style):
    """Deck panels, repair seams and tide-stained supports in pier-local coordinates."""
    x0, x1 = cx - sx / 2, cx + sx / 2
    y0, y1 = cy - sy / 2, cy + sy / 2
    out = []
    z = deck_z
    half, length = min(sx, sy) / 2, max(sx, sy)
    timber = style in ("hospital", "signal", "cove", "coal")
    seed = int(abs(cx) + abs(cy)) // 100

    def part(u0, v0, low, u1, v1, high, mat, uv="0 0 0 1 1"):
        # u across, v along. On the west pier v increases towards the shore.
        if sx > sy:
            u0, v0, u1, v1 = v0, u0, v1, u1
        out.append(box_brush(cx + u0, cy + v0, low, cx + u1, cy + v1, high, mat, top_uv=uv))

    top = TEX_BOARDS if timber else TEX_CONCRETE
    core = TEX_STONE if style == "cove" else TEX_TEAK if timber else TEX_CONCRETE_ALT
    part(-half, -length / 2, z - 24, half, length / 2, z - 7, core)
    # A continuous subdeck under flush planks. Short dark seams interrupt long runs
    # without adding raised collision strips or holes between neighbouring boards.
    count = round(length / (35 if timber else 232))
    for i in range(count):
        v = length * (i / count - 0.5)
        end = length * ((i + 1) / count - 0.5)
        seam = 1 if timber else 4
        wear = (i * 37 + seed * 13 + i * i) % 19
        mat = top
        if timber and wear < 5:
            mat = TEX_WOOD if wear < 3 else TEX_PLANK
        elif not timber and i == count // 3:
            mat = TEX_RUST if style == "fuel" else "textures/miltary_wall/concrete_c05"
        angle = 90 if sx > sy else 0
        uv = f"{(i * 53 + seed) % 128} {(i * 79) % 128} {angle} 0.7 0.7"
        part(-half, v, z - 7, half, end - seam, z, mat, uv)
        part(-half, end - seam, z - 7, half, end, z, TEX_TEAK if timber else TEX_METAL_DARK)

    bays = max(3, round(length / (348 if timber else 466)))
    for i in range(bays + 1):
        v = 32 - length / 2 + i * (length - 64) / bays
        for side in (-1, 1):
            u = side * (half - 30)
            tide = 5 + (17 * i + 3 * side + seed) % 12
            for low, high, mat in ((-224, -10, TEX_TEAK), (-10, tide, TEX_MOSS),
                                   (tide, z - 24, TEX_WOOD if timber else TEX_CONCRETE_ALT)):
                part(u - 14, v - 14, low, u + 14, v + 14, high, mat)
            # Leave both quarter-point ladders clear.
            if abs(abs(v) - length / 4) < 84:
                continue
            if (i + side + seed) % 3 or i in (0, bays):
                f = side * (half + 6)
                part(f - 6, v - 10, -22, f + 6, v + 10, z + 6, TEX_TEAK)
                part(f - 7, v - 11, z + 6, f + 7, v + 11, z + 10, TEX_RUST)
            if i in (0, bays) or (i + side) % 3 == 0:
                u = side * (half - 18)
                part(u - 7, v - 7, z, u + 7, v + 7, z + 15, TEX_METAL_DARK)
                part(u - 10, v - 12, z + 15, u + 10, v + 12, z + 19, TEX_RUST)

    if style == "fuel":
        for u in (half - 34, half - 16):
            # Route the line below deck past each ladder exit.
            for a, b in ((-630, -474), (-326, 326), (474, 580)):
                part(u - 6, a + 9, z + 8, u + 6, b - 9, z + 20, TEX_RUST)
                for v in (a, b - 9):
                    part(u - 8, v, z, u + 8, v + 9, z + 22, TEX_METAL_DARK)
    elif style == "hospital":
        out.extend(lean_to(cx - 61, cy + 58, z, 72, 192))
        part(-88, -14, z, -62, 132, z + 19, TEX_WOOD)
    elif style == "north":
        # Cantilevered loading bay on the side facing the depot.
        part(half, -185, z - 24, half + 106, 162, z, TEX_CONCRETE_ALT)
        for v in (-152, 128):
            part(half + 54, v - 14, -224, half + 82, v + 14, z - 24, TEX_WOOD)
    elif style == "signal":
        part(-half + 12, 122, z, -half + 22, 132, z + 182, TEX_TEAK)
        part(-half + 3, 121, z + 158, -half + 60, 133, z + 166, TEX_LIME)
    elif style == "seaplane":
        for u in (-97, 97):
            part(u - 3, -968, z, u + 3, 916, z + 2, TEX_METAL_DARK)
    # Mount climbable water ladders along both long flanks so swimmers can always climb onto the jetty!
    if sy >= sx:
        offsets = (-sy * 0.25, sy * 0.25) if sy >= 1200 else (0.0,)
        for dy in offsets:
            out.extend(pier_ladder_brushes(x0, cy + dy, "x", -1, -24.0, deck_z))
            out.extend(pier_ladder_brushes(x1, cy + dy, "x", +1, -24.0, deck_z))
    else:
        offsets = (-sx * 0.25, sx * 0.25) if sx >= 1200 else (0.0,)
        for dx in offsets:
            out.extend(pier_ladder_brushes(cx + dx, y0, "y", -1, -24.0, deck_z))
            out.extend(pier_ladder_brushes(cx + dx, y1, "y", +1, -24.0, deck_z))
    return out


def airstrip_brushes(x0, y0, x1, y1, z):
    """The rolling surface and wheel marks are terrain. Keep all furniture off it."""
    out = lean_to(520, -6110, z, 240, 126)
    out.extend(lean_to(3480, -6120, z, 164, 108, TEX_BOARDS))
    for x in (x0, x0 + 600, x1 - 600, x1):
        for y in (y0 - 24, y1 + 24):
            out.append(box_brush(x - 14, y - 6, z - 6, x + 14, y + 6, z + 9, TEX_TEAK))
            out.append(box_brush(x - 16, y - 7, z + 9, x + 16, y + 7, z + 18, TEX_LIME))
    # A striped, tapered windsock hangs downwind from the swivel.
    out.append(box_brush(852, -6148, z - 6, 860, -6140, z + 208, TEX_WOOD))
    out.append(box_brush(855, -6146, z + 191, 875, -6142, z + 195, TEX_METAL_DARK))

    def edge(k):
        return 18 * k, 193 - 1.1 * k * k, 14 - 1.8 * k

    for i in range(5):
        x, mid, r = edge(i)
        xx, end, rr = edge(i + 1)
        out.append(prism_brush(874, z, -6144 - r * 0.62, -6144 + r * 0.62,
                                 [(x, mid - r), (xx, end - rr), (xx, end + rr), (x, mid + r)],
                                 TEX_RUST if i % 2 == 0 else TEX_LIME))
    return out


def shop_details(shop: Shop, z: float) -> list[str]:
    """Fittings keyed to the joists, rail, counter and shelves of build_shop_house."""
    out = []

    def part(x0, y0, z0, x1, y1, z1, material):
        out.append(box_brush(*shop.point(x0, y0), z + z0,
                             *shop.point(x1, y1), z + z1, material))

    # Each fitting is supported by the shared counter (top +52) or a shelf.
    if shop.use == "grocer":
        for x, height in ((-108, 13), (-80, 8), (-52, 17)):
            part(x, 13, 52, x + 24, 31, 52 + height, TEX_PLANK)
        for h in (25, 49, 73):
            part(-21, 102, h, 5, 116, h + 15, TEX_SANDBAG)
        # Sun blind bound up under the eaves.
        part(-145, -114, 222, 3, -104, 236, TEX_LIME)
        for x in (-123, -16):
            part(x, -116, 220, x + 4, -102, 237, TEX_TEAK)
    elif shop.use == "post":
        # Sorting slots, stacked letters and a bound parcel.
        for x in (-9, 9):
            for h in (25, 49, 73):
                part(x, 101, h, x + 2, 117, h + 21, TEX_PLANK)
        part(-120, 12, 52, -92, 32, 67, TEX_SANDBAG)
        part(-110, 11, 52, -107, 33, 69, TEX_BOARDS)
        part(-56, 14, 52, -33, 30, 56, TEX_LIME)
        # Slatted screen at the closed end of the upper veranda.
        for h in range(172, 236, 10):
            part(153, -122, h, 158, -80, h + 6, TEX_TEAK)
    elif shop.use == "dispensary":
        # Whitewashed rain hood with paired brackets.
        part(-146, -172, 105, 146, -130, 112, TEX_LIME)
        for x in (-137, 125):
            part(x, -157, 98, x + 12, -124, 105, TEX_BOARDS)
        for x in (-95, -83, -71):
            part(x, 20, 52, x + 8, 28, 64, TEX_LIME)
            part(x + 1, 21, 64, x + 7, 27, 67, TEX_METAL_DARK)
    elif shop.use == "repair":
        # Staggered replacement panels over the east wall and a rusted drip rail.
        for i, h in enumerate((80, 98, 90)):
            part(160, -63 + i * 30, 12, 164, -34 + i * 30, h, TEX_TIN)
        part(160, -68, 98, 170, 30, 104, TEX_RUST)
        part(-101, 14, 52, -63, 30, 65, TEX_RUST)
        part(-103, 12, 65, -61, 32, 68, TEX_METAL_DARK)
    else:
        # Bedding hung out over the rail. Keep the full balcony door clear.
        for x, drop in ((-139, 48), (65, 32)):
            part(x, -134, 166 - drop, x + 60, -130, 169, TEX_LIME)
            part(x, -130, 166, x + 60, -120, 169, TEX_LIME)
        part(-75, 12, 52, -38, 32, 56, TEX_BOARDS)
        part(-72, 14, 56, -41, 30, 58, TEX_LIME)
    return out


def settlement_brushes(town, civil, shrine, ground_z):
    """Low plot boundaries and open work spaces. Keep road crossings and entries clear."""
    out = []

    fence_posts = set()

    def fence(x, y, length, along_y=False):
        count = math.ceil(length / 96)
        for i in range(count + 1):
            d = i * length / count
            px, py = (x, y + d) if along_y else (x + d, y)
            if (px, py) not in fence_posts:
                fence_posts.add((px, py))
                out.append(box_brush(px - 4, py - 4, town - 6, px + 4, py + 4, town + 46, TEX_TEAK))
            if i < count:
                end = length / count - 4
                for h in (14, 32):
                    if along_y:
                        out.append(box_brush(px - 2, py + 4, town + h, px + 2, py + end,
                                             town + h + 6, TEX_BOARDS))
                    else:
                        out.append(box_brush(px + 4, py - 2, town + h, px + end, py + 2,
                                             town + h + 6, TEX_BOARDS))

    # School yard, rear garden fences and a break for the lane to Comms Ridge.
    fence(-440, -4530, 366, True)
    fence(-440, -4164, 372)
    fence(384, -4200, 260)
    fence(1740, -4112, 280, True)
    fence(1960, -4110, 330)
    fence(422, -5380, 264)
    fence(824, -5380, 168)
    fence(2300, -5356, 138)
    # Short clothes lines with linen and two open garden sheds.
    for x, y in ((1830, -4190), (477, -5322)):
        for dx in (0, 146):
            out.append(box_brush(x + dx - 3, y - 3, town - 4, x + dx + 3, y + 3,
                                 town + 84, TEX_WOOD))
        out.append(box_brush(x + 3, y - 1, town + 78, x + 143, y + 1, town + 80, TEX_TEAK))
        for dx, width, drop, cloth in ((9, 38, 36, TEX_LIME), (55, 28, 24, TEX_BOARDS),
                                       (92, 45, 47, "textures/egypt_walls_sd/stucco02")):
            out.append(box_brush(x + dx, y - 2, town + 78 - drop, x + dx + width, y + 2,
                                 town + 78, cloth))
    out.extend(lean_to(1940, -3860, town, 156, 92))
    out.extend(lean_to(490, -5060, town, 122, 114, TEX_BOARDS))
    # Sloping canvas awnings on two open shop fronts, below the existing balconies.
    for x, y in ((600, -4528), (1400, -4128)):
        for i in range(7):
            a = x - 119 + 34 * i
            out.append(box_brush(a, y - 82, town + 113, a + 34, y, town + 130,
                                 TEX_LIME if i % 2 else "textures/egypt_walls_sd/stucco02",
                                 top_plane=(town + 117, town + 130, town + 117)))
    # Catholic church faces west. Leave a broad forecourt between the two wall returns.
    for y in (-4990, -4600):
        out.append(box_brush(2680, y - 8, town - 10, 3180, y + 8, town + 32, TEX_TOWN))
        out.append(box_brush(2667, y - 13, town - 8, 2693, y + 13, town + 52, TEX_STONE))
    # The gate opens onto a sheltered path at the civil hospital, with stepped
    # retaining walls at the edge of the cut rather than a featureless round pad.
    out.extend(lean_to(6200, -1918, civil, 158, 146))
    for side in (-1, 1):
        x = 6200 + side * 148
        out.append(box_brush(x, -2074, civil - 24, x + side * 268, -2048, civil + 34, TEX_TOWN))
        for i in range(4):
            y = -2010 + i * 172
            x = 6200 + side * (444 + 14 * (i % 2))
            out.append(box_brush(x - 15, y, civil - 82, x + 15, y + 172, civil + 38 - 5 * i,
                                 TEX_BASALT, top_tex=TEX_STONE))
    # 1024 px basalt repeats every 128 u on the cheeks. Cap each pair of steps
    # with dressed stone, keeping the terrain foliage texture off the masonry.
    for side in (-1, 1):
        y = -2800 + side * 82
        for i in range(8):
            x = 8000 + i * 87.5
            top = shrine - (7 - i) * 30 + 18
            out.append(box_brush(x, y - 16, top - 94, x + 87.5, y + 16, top, TEX_BASALT,
                                 top_tex=TEX_STONE, top_uv="0 0 0 0.25 0.25",
                                 side_uv="0 0 0 0.125 0.125"))
        for i in range(4):
            x = 8900 + i * 146
            y = -2800 + side * (320 + (i % 2) * 25)
            bottom = min(shrine, ground_z(x, y), ground_z(x + 146, y)) - 64
            out.append(box_brush(x, y - 18, bottom, x + 146, y + 18, shrine + 27, TEX_BASALT,
                                 top_tex=TEX_STONE if i % 3 else TEX_MOSS))
    # Stone purification basin off the south side of the approach, with a bamboo spout.
    x, y = 8880, -2970
    out.append(box_brush(x - 38, y - 24, shrine - 12, x + 38, y + 24, shrine + 30, TEX_STONE,
                         top_tex="textures/dublonisland/lagoon_water"))
    for side in (-1, 1):
        out.append(box_brush(x - 38, y + side * 21 - 3, shrine + 30,
                             x + 38, y + side * 21 + 3, shrine + 37, TEX_BASALT))
        out.append(box_brush(x + side * 35 - 3, y - 18, shrine + 30,
                             x + side * 35 + 3, y + 18, shrine + 37, TEX_BASALT))
    out.append(box_brush(x - 4, y - 36, shrine - 6, x + 4, y - 28, shrine + 55, TEX_TEAK))
    out.append(box_brush(x - 3, y - 36, shrine + 55, x + 3, y, shrine + 61, TEX_WOOD))
    return out


def prism_brush(
    offset: float,
    z: float,
    start: float,
    end: float,
    ring: list[tuple[float, float]],
    tex: str = TEX_METAL,
    *,
    along_x: bool = False,
    transform=None,
) -> str:
    """Extrude a convex X-Z (or Y-Z for along_x) ring with either winding."""
    def point(u, v, h):
        xyz = (v, u, h) if along_x else (u, v, h)
        return transform(*xyz) if transform else xyz

    pts = [(offset + du, z + dz) for du, dz in ring]
    cu = sum(u for u, _ in pts) / len(pts)
    cz = sum(pz for _, pz in pts) / len(pts)
    centre = point(cu, 0.5 * (start + end), cz)

    def face(p1, p2, p3) -> str:
        u = [p3[i] - p1[i] for i in range(3)]
        v = [p2[i] - p1[i] for i in range(3)]
        n = (u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0])
        if sum(n[i] * (p1[i] - centre[i]) for i in range(3)) < 0.0:
            p2, p3 = p3, p2
        return " ".join(f"( {fmt(q[0])} {fmt(q[1])} {fmt(q[2])} )" for q in (p1, p2, p3)) + f" {tex} 0 0 0 1 1"

    planes = [face(*(point(u, v, h) for u, h in pts[:3])) for v in (start, end)]
    for (u, h), (next_u, next_h) in zip(pts, pts[1:] + pts[:1]):
        planes.append(face(point(u, start, h), point(u, end, h), point(next_u, start, next_h)))
    return "{\n" + "\n".join(planes) + "\n}"


def nenengua_landslide_brushes(ground_z) -> list[str]:
    """One switchable rockfall across the upper road, centred on its level pad."""
    # Local centre, radii, height and yaw. Interlock the tall spine across the
    # road and scatter the smaller fragments down both approaches.
    rocks = [
        (-12, 8, 76, 63, 154, -24),
        (12, -69, 63, 50, 108, 13),
        (26, 69, 66, 47, 122, -9),
        (-61, 59, 52, 46, 82, 52),
        (66, -13, 53, 46, 73, 128),
        (-71, -43, 48, 42, 63, -67),
        (-91, 12, 29, 27, 37, 36),
        (85, 45, 32, 24, 41, 76),
        (-44, -93, 27, 19, 29, 11),
        (73, -84, 25, 27, 32, -35),
        (-26, 96, 29, 22, 39, 167),
    ]
    ring = [(-1, -0.26), (-0.5, -1), (0.57, -0.82), (1, 0.24), (0.36, 0.93), (-0.67, 0.72)]
    brushes = []
    # Vary the height of the widest section, crown width and fracture angle.
    profiles = [(0.46, 0.42, 0.18), (0.28, 0.58, -0.14), (0.58, 0.32, -0.21), (0.35, 0.5, 0.12)]
    for index, (dx, dy, rx, ry, height, yaw) in enumerate(rocks):
        waist, crown, tilt = profiles[index % len(profiles)]
        x, y = 13800 + dx, 400 + dy
        z = ground_z(x, y)
        c, s = math.cos(math.radians(yaw)), math.sin(math.radians(yaw))

        def point(u, v, h):
            return f"( {fmt(x + u * rx * c - v * ry * s)} {fmt(y + u * rx * s + v * ry * c)} {fmt(z + h)} )"

        # Outward .map planes around a counterclockwise shoulder. Each rock
        # tapers into the soil and breaks into steeper facets below a tilted cap.
        shoulder = [point(u, v, height * (waist + tilt * u)) for u, v in ring]
        faces = [
            (point(0, 0, -12), point(1, 0, -12), point(0, 1, -12)),
            (point(0, 0, height), point(0, 1, height * 0.81), point(1, 0, height * 1.13)),
        ]
        for i, (u, v) in enumerate(ring):
            a, b = shoulder[i], shoulder[(i + 1) % len(ring)]
            faces.append((a, b, point(u * 0.82, v * 0.82, -12)))
            faces.append((a, point(u * crown + tilt, v * crown - 0.08, height), b))
        uv = f"{dx} {dy} {yaw} 0.375 0.375"
        planes = [f"{a} {b} {d} {TEX_BASALT} {uv}" for a, b, d in faces]
        brushes.append("{\n" + "\n".join(planes) + "\n}")
    return brushes


def kuchua_wreck_brushes() -> list[str]:
    """Match build_bridge_destroyed in props/military/build_military.py after the 90° yaw."""
    # Cross-section of the slab, parapets, coping, curbs and four underside girders.
    parts = [(-168, 168, -24, 0)]
    for side in (-1, 1):
        for inner, outer, bottom, top in ((152, 169.5, 0, 32), (150, 171.5, 32, 36), (142, 152, 0, 6)):
            parts.append((side * inner, side * outer, bottom, top))
    for x in (-112, -38, 38, 112):
        parts.append((x - 10, x + 10, -60, -24))

    brushes = []
    # Rotate around the abutment lips, leaving clear water between the broken ends.
    for hinge, direction, length, degrees in ((5288, 1, 416, 20.5), (6312, -1, 384, 22)):
        angle = math.radians(degrees)
        c, s = math.cos(angle), math.sin(angle)
        for x0, x1, bottom, top in parts:
            ring = [(direction * (u * c + h * s), h * c - u * s)
                    for u, h in ((0, bottom), (length, bottom), (length, top), (0, top))]
            brushes.append(prism_brush(hinge, 80, -1600 + x0, -1600 + x1, ring,
                                       "textures/common/caulk", along_x=True))
    return brushes


def octagon_ring(flat: float, corner: float) -> list[tuple[float, float]]:
    """Octagon cross-section reaching `flat` on the axes with `corner` chamfer offsets."""
    return [
        (flat, -corner), (flat, corner), (corner, flat), (-corner, flat),
        (-flat, corner), (-flat, -corner), (-corner, -flat), (corner, -flat),
    ]


def harbor_boom_brushes(x: float, y0: float, y1: float, *, along_x=False) -> list[str]:
    """Floating anti-boat boom along either axis: half-submerged octagonal steel drum floats strung on one
    line, each with two raised hoops and a lifting lug, over a hanging chain curtain whose top
    edge is the cable between the drums and which keeps one unbroken hull-stopping barrier from
    end to end. All of it belongs to one sinking `func_door`."""
    def box(a, b, lo, c, d, hi, mat):
        return box_brush(b, a, lo, d, c, hi, mat) if along_x else box_brush(a, b, lo, c, d, hi, mat)

    out = [box(x - 4.0, y0, -72.0, x + 4.0, y1, 9.0, TEX_METAL_DARK)]
    n = max(2, round((y1 - y0) / 256.0))
    seg = (y1 - y0) / n
    drum = octagon_ring(28.0, 12.0)
    hoop = octagon_ring(31.0, 13.0)
    for i in range(n):
        cy = y0 + (i + 0.5) * seg
        out.append(prism_brush(x, 4.0, cy - 72.0, cy + 72.0, drum, TEX_METAL, along_x=along_x))
        for hy in (cy - 52.0, cy + 44.0):
            out.append(prism_brush(x, 4.0, hy, hy + 8.0, hoop, TEX_METAL_DARK, along_x=along_x))
        out.append(box(x - 3.0, cy - 10.0, 30.0, x + 3.0, cy + 10.0, 42.0, TEX_METAL_DARK))
    return out


def harbor_quay_brushes():
    """The town road ends at the gate. Its opening leads straight onto the cargo pier."""
    out = []
    # Buttressed seawall, with continuous returns down the beach. Overlap the
    # outside edges of the tapered gate piers but leave the entire breach clear.
    for side in (-1, 1):
        end = 5200 + side * 608
        out.append(box_brush(5200 + side * 118, -5418, 32, end, -5382, 170, TEX_CONCRETE))
        out.append(box_brush(5200 + side * 120, -5422, 170, end, -5378, 180, TEX_CONCRETE_ALT))
        for dx in (156, 354, 570):
            x = 5200 + side * dx
            out.append(box_brush(x - 12, -5428, 32, x + 12, -5372, 166, TEX_CONCRETE_ALT))
        for i, top in enumerate((170, 142, 106, 72)):
            y = -5378 - i * 216
            out.append(box_brush(end, y - 216, -72, end + side * 40, y, top, TEX_CONCRETE))
            out.append(box_brush(end if i == 0 else end - side * 4, y - 216, top, end + side * 44, y,
                                 top + 10, TEX_CONCRETE_ALT))
    # Flush apron either side of the gate sill. A clear central lane down to
    # the water, a covered holding area, and the checkpoint office pad.
    out.extend([
        # Turn off the town road from the north-west, then pass straight through.
        box_brush(4792, -5240, 42, 5084, -5056, 68, TEX_CONCRETE_ALT, top_plane=(65, 65, 68)),
        box_brush(5084, -5368, 42, 5316, -5056, 68, TEX_CONCRETE),
        box_brush(5064, -5728, 42, 5336, -5432, 68, TEX_CONCRETE),
        box_brush(5376, -5832, 32, 5704, -5464, 68, TEX_CONCRETE_ALT),
        box_brush(4800, -5896, 22, 5056, -5712, 68, TEX_CONCRETE),
        box_brush(4816, -5880, 68, 4912, -5784, 100, TEX_BOARDS),
        box_brush(4918, -5876, 68, 4974, -5794, 112, TEX_WOOD),
        box_brush(4826, -5860, 100, 4898, -5798, 138, TEX_PLANK),
    ])
    out.extend(lean_to(4928, -5804, 68, 232, 158))
    out.extend(pier_brushes(5200, -6448, 288, 1440, 68, "quay"))
    # Keep a continuous way out at the shallow head of the berth for swimmers.
    out.append(ramp_south_brush(5424, 5648, -6000, -5832, 60, 68, 24, TEX_CONCRETE))
    out.append(ramp_south_brush(5424, 5648, -6400, -6000, -16, 60, 24, TEX_CONCRETE))
    # The breakwater and the wharf enclose a 464 u berth. Its mouth and
    # the distant bay boom share a relay, but have separate mover bounds.
    out.append(box_brush(5808, -7168, -128, 5968, -6242, 56, TEX_CONCRETE_ALT))
    out.append(box_brush(5806, -7168, 56, 5970, -6242, 68, TEX_CONCRETE))
    for y in (-6300, -6540, -6780, -7120):
        out.append(box_brush(5792, y - 12, -48, 5808, y + 12, 64, TEX_TEAK))
        out.append(box_brush(5820, y - 10, 68, 5840, y + 10, 88, TEX_METAL_DARK))
    out.extend(pier_ladder_brushes(5808, -6660, "x", -1, -24, 68))
    # Winch drums and cheeks at both ends of the floating line.
    for x in (5290, 5832):
        out.append(box_brush(x - 26, -7028, 68, x + 26, -6972, 76, TEX_METAL_DARK))
        for dx in (-20, 20):
            out.append(box_brush(x + dx - 3, -7024, 76, x + dx + 3, -6976, 113, TEX_RUST))
        out.append(prism_brush(-7000, 95, x - 17, x + 17, octagon_ring(17, 7),
                               TEX_METAL_DARK, along_x=True))
    return out


def manifold_brushes(z):
    """Continue the pump model's outer pipe stubs to the north and west tanks."""
    out = []
    for side, stop in ((-1, -6840), (1, -5800)):
        x0 = -6000 + side * 150
        for y in (-9624, -9576):
            out.append(prism_brush(y, z + 18, min(x0, stop), max(x0, stop),
                                   octagon_ring(7, 3), TEX_RUST, along_x=True))
        for x in range(x0 + side * 24, stop, side * 144):
            out.append(box_brush(x - 8, -9636, z - 12, x + 8, -9564, z + 11, TEX_CONCRETE))
            for y in (-9624, -9576):
                out.append(prism_brush(y, z + 18, x - 2, x + 2, octagon_ring(10, 4),
                                       TEX_METAL_DARK, along_x=True))
    # The lines turn together around the east corner. The outer run is
    # extended to meet its elbow, leaving the pump's south door clear.
    out.append(prism_brush(-9624, z + 18, -5800, -5752, octagon_ring(7, 3), TEX_RUST, along_x=True))
    for x, y in ((-5800, -9576), (-5752, -9624)):
        out.append(prism_brush(x, z + 18, y, -9340, octagon_ring(7, 3), TEX_RUST))
        out.append(box_brush(x - 9, y - 9, z - 8, x + 9, y + 9, z + 27, TEX_METAL_DARK))
    for y in (-9500, -9380):
        out.append(box_brush(-5812, y - 8, z - 12, -5740, y + 8, z + 11, TEX_CONCRETE))
    return out


# The depot and all three carts lie along a 2:1 line down to the shore.
RAIL_YAW = math.degrees(math.atan2(1, 2))
RAIL_CARTS = (13700, 14200, 14700)


def depot_siding(ground_z):
    """Continue the depot GLB's 84 u gauge, including the sloping coastal stretch."""
    track, carts = [], {}
    scale = math.hypot(1, 0.5)

    def xy(x, across):
        return x - 0.5 * across / scale, 16800 + (x - 13200) / 2 + across / scale

    def bed(x):
        return max(ground_z(*xy(x, v)) for v in (-65, -42, 0, 42, 65))

    def section(x0, x1, v0, v1, low, high, mat, height):
        def place(x, v, z):
            return (*xy(x, v), height(x) + z)

        return prism_brush(0, 0, x0, x1, [(v0, low), (v1, low), (v1, high), (v0, high)],
                           mat, along_x=True, transform=place)

    # End the rails flush against both ends of the destructible stockpile.
    for start, end in ((12600, 13200 - 96 / scale), (13200 + 96 / scale, 15060)):
        count = math.ceil((end - start) / 80)
        step = (end - start) / count
        for i in range(count):
            a, b = start + i * step, start + (i + 1) * step
            za, zb = bed(a), bed(b)

            def grade(x, a=a, za=za, zb=zb):
                return za + (zb - za) * (x - a) / step

            track.append(section(a, b, -65, 65, -24, 1, TEX_BASALT, grade))
            for t in (0.25, 0.75):
                x = a + t * step
                track.append(section(x - 6, x + 6, -63, 63, 1, 5, TEX_TEAK, grade))
            for v in (-42, 42):
                track.append(section(a, b, v - 5, v + 5, 5, 11, TEX_RUST, grade))
            for cx in RAIL_CARTS:
                if a <= cx < b:
                    # Each little flatbed and its cargo leave with the existing event.
                    def cart(u0, u1, v0, v1, lo, hi, mat):
                        return section(cx + u0, cx + u1, v0, v1, lo, hi, mat, grade)

                    carts[cx] = [cart(-48, 48, -54, 54, 20, 27, TEX_METAL_DARK)]
                    for v in (-42, 42):
                        carts[cx].append(cart(-38, 38, v - 6, v + 6, 11, 20, TEX_RUST))
                    for u in (-22, 22):
                        carts[cx].append(cart(u - 20, u + 20, -44, 44, 27, 60, TEX_BOARDS))
                        for dx in (-13, 13):
                            carts[cx].append(cart(u + dx - 2, u + dx + 2, -46, 46, 27, 62, TEX_METAL))
    # Buffer stops, with loading space alongside the depot on its hospital side.
    for x in (12612, 15048):
        for v in (-42, 42):
            track.append(section(x - 6, x + 6, v - 6, v + 6, 10, 35, TEX_METAL_DARK, bed))
        track.append(section(x - 7, x + 7, -56, 56, 35, 46, TEX_WOOD, bed))
    track.extend(lean_to(13180, 17040, ground_z(13180, 17040), 284, 158))
    return track, carts


def tunnel_box_segment(
    x0: float,
    y0: float,
    x1: float,
    y1: float,
    floor_z: float,
    clear_h: float = 128.0,
    wall_t: float = 24.0,
    open_ends: str = "x",
    tex: str = TEX_CONCRETE_ALT,
    floor_drop: float = 0.0,
) -> list[str]:
    """Hollow subterranean concrete/rock tunnel tube with floor, ceiling, and side walls.

    Side walls span strictly `z0_floor..z1` between the floor top and roof bottom so no two
    brushes ever share coplanar side faces (zero Z-fighting).
    Set `floor_drop = 10.0` when wrapping GLB vaults/drifts that supply their own 8 u floor slab
    at `z = floor_z - 8 .. floor_z` so the casing floor never Z-fights with the GLB floor.
    """
    x0, x1 = min(x0, x1), max(x0, x1)
    y0, y1 = min(y0, y1), max(y0, y1)
    z0_floor = floor_z - floor_drop
    z0, z1 = floor_z, floor_z + clear_h
    if open_ends == "x":
        out = [
            box_brush(x0, y0 - wall_t, z0_floor - wall_t, x1, y1 + wall_t, z0_floor, tex),  # Floor
            box_brush(x0, y0 - wall_t, z1, x1, y1 + wall_t, z1 + wall_t, tex),              # Roof
            box_brush(x0, y0 - wall_t, z0_floor, x1, y0, z1, tex),                          # South wall
            box_brush(x0, y1, z0_floor, x1, y1 + wall_t, z1, tex),                          # North wall
        ]
    else:
        out = [
            box_brush(x0 - wall_t, y0, z0_floor - wall_t, x1 + wall_t, y1, z0_floor, tex),  # Floor
            box_brush(x0 - wall_t, y0, z1, x1 + wall_t, y1, z1 + wall_t, tex),              # Roof
            box_brush(x0 - wall_t, y0, z0_floor, x0, y1, z1, tex),                          # West wall
            box_brush(x1, y0, z0_floor, x1 + wall_t, y1, z1, tex),                          # East wall
        ]
    return out


def tunnel_room_with_doors(
    x0: float,
    y0: float,
    x1: float,
    y1: float,
    floor_z: float,
    clear_h: float = 128.0,
    wall_t: float = 24.0,
    doors: Iterable[tuple[str, float, float, float]] = (),
    tex: str = TEX_CONCRETE_ALT,
) -> list[str]:
    """Enclosed subterranean chamber with explicit rectangular doorways punched through walls.

    Walls meet at non-overlapping mitered corners (`west/east` span `y0..y1`, `south/north` span
    `x0 - wall_t .. x1 + wall_t`) and sit strictly between floor top `z0` and roof bottom `z1`
    so zero brushes ever share coplanar faces.
    """
    x0, x1 = min(x0, x1), max(x0, x1)
    y0, y1 = min(y0, y1), max(y0, y1)
    z0, z1 = floor_z, floor_z + clear_h
    out = [
        # Keep floor slab strictly inside (x0..x1, y0..y1) so GLB portals & vaults butt-jointed
        # against doorway edges never overlap the room floor by `wall_t`.
        box_brush(x0, y0, z0 - wall_t, x1, y1, z0, tex),  # Floor
        box_brush(x0 - wall_t, y0 - wall_t, z1, x1 + wall_t, y1 + wall_t, z1 + wall_t, tex),  # Roof
    ]
    by_side: dict[str, list[tuple[float, float, float]]] = {"south": [], "north": [], "west": [], "east": []}
    for side, a0, a1, dh in doors:
        by_side[side].append((min(a0, a1), max(a0, a1), min(dh, clear_h)))

    def emit_wall(axis: str, span0: float, span1: float, w0: float, w1: float, ops: list[tuple[float, float, float]]) -> None:
        cuts = sorted({span0, span1, *[max(span0, min(span1, o[0])) for o in ops], *[max(span0, min(span1, o[1])) for o in ops]})
        for u0, u1 in zip(cuts[:-1], cuts[1:]):
            if u1 - u0 < 1.0:
                continue
            mid = 0.5 * (u0 + u1)
            hit = [o for o in ops if o[0] <= mid <= o[1]]
            if not hit:
                if axis == "x":
                    out.append(box_brush(u0, w0, z0, u1, w1, z1, tex))
                else:
                    out.append(box_brush(w0, u0, z0, w1, u1, z1, tex))
            else:
                dh = max(o[2] for o in hit)
                if dh < clear_h - 1.0:
                    if axis == "x":
                        out.append(box_brush(u0, w0, z0 + dh, u1, w1, z1, tex))
                    else:
                        out.append(box_brush(w0, u0, z0 + dh, w1, u1, z1, tex))

    # Extend the wall returns past the arch face by two units. The room
    # floor and ceiling still run to the socket, covering the full wall thickness.
    reveal = 2.0
    emit_wall("x", x0 - wall_t, x1 + wall_t, y0 - wall_t, y0 + reveal, by_side["south"])
    emit_wall("x", x0 - wall_t, x1 + wall_t, y1, y1 + wall_t, by_side["north"])
    emit_wall("y", y0 + reveal, y1, x0 - wall_t, x0 + reveal, by_side["west"])
    emit_wall("y", y0 + reveal, y1, x1 - reveal, x1 + wall_t, by_side["east"])
    return out


def add_sealed_cutout(
    world_brushes: list[str], entities: list[str], portal: Portal, sample,
) -> None:
    """Frame the actual punched cells, including the uphill edge and both shoulders."""
    x0, y0, x1, y1 = portal.bounds()
    z = portal.floor
    half_width, clearance = portal.opening
    left, right = portal.span
    # Sample every rear vertex. A tall interior vertex can exceed both corner heights.
    rim = max(sample(*portal.xy(CELL, u)) for u in range(left, right + 1, CELL))
    crest = math.ceil(rim) + 32
    lintel = z + clearance

    def rock(d0, d1, u0, u1, bottom, top):
        ax, ay = portal.xy(d0, u0)
        bx, by = portal.xy(d1, u1)
        world_brushes.append(box_brush(ax, ay, bottom, bx, by, top, TEX_BASALT))

    # Underlap the terrain and the kit's 8-unit floor. Keep the back edge close to
    # the rim so this slab cannot project into the descending citadel stairs.
    rock(-18, CELL + 12, left - 28, right + 28, z - 96, z - 14)
    back = max(CELL + 10, portal.socket_depth + 3)
    rock(-6, back, left - 16, portal.center - half_width, z - 14, lintel)
    rock(-6, back, portal.center + half_width, right + 16, z - 14, lintel)

    # Follow the bank up from the arch to the high rim. A flat cap at the crest
    # would leave a sheer rectangular tower above each entrance.
    ax, ay = portal.xy(6, left - 16)
    bx, by = portal.xy(CELL, right + 16)
    low = lintel + 36
    start, end = (low, crest) if portal.inward > 0 else (crest, low)
    top = (start, start, end) if portal.along_x else (start, end, start)
    world_brushes.append(box_brush(ax, ay, lintel, bx, by, crest, TEX_BASALT, top_plane=top))
    # Recess the rear seam behind the rim and step the cap down under the sloped rock.
    rock(CELL - 2, back, left - 16, right + 16, lintel, low - 3)

    # Inset the trigger slightly so plane rounding cannot stamp a neighbouring cell.
    entities.append(entity_block(
        {"classname": "func_terrain_cutout", "targetname": "cutout_" + portal.name},
        brushes=[box_brush(x0 + 2, y0 + 2, z - 4, x1 - 2, y1 - 2, lintel, TEX_TRIGGER)],
    ))


def add_spawn_cluster(
    entities: list[str],
    classname: str,
    cx: float,
    cy: float,
    z: float | None,
    yaw: float,
    count: int = 8,
    spacing: float = 72.0,
    cols: int = 4,
    extra: dict[str, object] | None = None,
    comment: str = "",
    ground_fn=None,
) -> None:
    """Place a tidy grid of player spawn points with zero overlap."""
    rows = math.ceil(count / cols)
    idx = 0
    for r in range(rows):
        for c in range(cols):
            if idx >= count:
                break
            ox = cx + (c - (cols - 1) / 2.0) * spacing
            oy = cy + (r - (rows - 1) / 2.0) * spacing
            sz = z if z is not None else (ground_fn(ox, oy, 64.0) if ground_fn is not None else 64.0)
            props: dict[str, object] = {
                "classname": classname,
                "origin": f"{fmt(ox)} {fmt(oy)} {fmt(sz + 28)}",
                "angle": fmt(yaw),
            }
            if extra:
                props.update(extra)
            entities.append(entity_block(props, comment=comment if idx == 0 else ""))
            idx += 1


def load_heightfield_sampler():
    """Load the 4x4 16-bit PNG heightfield tiles into a collision-triangle sample_terrain_z(x, y) function."""
    try:
        from PIL import Image
        import numpy as np
    except ImportError:
        return None

    master = np.zeros((1025, 1025), dtype=np.float64)
    terrain_dir = ROOT / "terrain"
    for row in range(4):
        for col in range(4):
            p = terrain_dir / f"tile_{col}{row}_height.png"
            if not p.is_file():
                return None
            arr = np.asarray(Image.open(p), dtype=np.float64)
            master[row * 256 : row * 256 + 257, col * 256 : col * 256 + 257] = arr

    min_z, max_z = -512.0, 3584.0
    scale = (max_z - min_z) / 65535.0

    def sample(x: float, y: float) -> float:
        fx = max(0.0, min(1024.0, (x + 32768.0) / 64.0))
        fy = max(0.0, min(1024.0, (y + 32768.0) / 64.0))
        ix = min(1023, int(fx))
        iy = min(1023, int(fy))
        tx = fx - ix
        ty = fy - iy
        v00 = master[iy, ix]
        v10 = master[iy, ix + 1]
        v01 = master[iy + 1, ix]
        v11 = master[iy + 1, ix + 1]
        if tx >= ty:
            v = v00 + tx * (v10 - v00) + ty * (v11 - v10)
        else:
            v = v00 + ty * (v01 - v00) + tx * (v11 - v01)
        return min_z + v * scale

    return sample


def build_map() -> str:
    sampler = load_heightfield_sampler()
    if sampler is None:
        raise RuntimeError("Portal seals require the 16 terrain tiles, NumPy and Pillow")

    portals = {portal.name: portal for portal in PORTALS}

    def ground_z(x: float, y: float, fallback: float = 64.0) -> float:
        return sampler(x, y)

    def footprint_min_z(cx: float, cy: float, half_x: float, half_y: float, fallback: float = 64.0) -> float:
        pts = [
            (cx, cy),
            (cx - half_x, cy - half_y),
            (cx + half_x, cy - half_y),
            (cx - half_x, cy + half_y),
            (cx + half_x, cy + half_y),
        ]
        return min(sampler(px, py) for px, py in pts)

    def footprint_max_z(cx: float, cy: float, half_x: float, half_y: float, fallback: float = 64.0) -> float:
        zs = [
            sampler(cx + dx, cy + dy)
            for dx in (-half_x, -half_x * 0.5, 0.0, half_x * 0.5, half_x)
            for dy in (-half_y, -half_y * 0.5, 0.0, half_y * 0.5, half_y)
        ]
        return max(zs)

    def site_z(x: float, y: float, default_z: float) -> float:
        return ground_z(x, y, default_z)

    world_brushes: list[str] = []
    entities: list[str] = []

    # ------------------------------------------------------------------
    # 1. ALLIES HQ: NUKAN SEAPLANE BASE (South Peninsula)
    # ------------------------------------------------------------------
    z_apron = site_z(-8800, -16200, 64.0)
    # West & East Concrete Seaplane Ramps (strictly +8..+16 u above beach slope -> ZERO sand Z-fighting!)
    for rx0, rx1 in ((-10640, -9360), (-7840, -6560)):
        world_brushes.append(ramp_south_brush(rx0, rx1, -19000, -17600, -76, 74, 32, TEX_CONCRETE))
        # Gentle apron lip down from +74 to +65 (+1 u above flat +64 apron -> ZERO grazing!)
        world_brushes.append(ramp_south_brush(rx0, rx1, -17600, -17440, 74, 65, 32, TEX_CONCRETE))
    # Seaplane Central Pier (+2u proud of +64 apron lip -> zero apron-edge shimmer) & Kokuso Crane / Coal Docks
    world_brushes.extend(pier_brushes(-8600, -18700, 256, 2200, 66, "seaplane"))
    world_brushes.extend(pier_brushes(-4600, -17900, 320, 1800, 64, "crane"))
    world_brushes.extend(pier_brushes(-3600, -17650, 256, 1300, 64, "coal"))
    # Common cross-wharf, with an open service lane to the apron.
    world_brushes.append(box_brush(-5400, -17000, 40, -3472, -16840, 64, TEX_BOARDS))
    for x in (-5140, -4600, -4050, -3600):
        world_brushes.append(box_brush(x - 15, -16945, -224, x + 15, -16915, 40, TEX_TEAK))
    # Seaplane HQ & Hangar use authored ijn_seaplane_hq.glb + jp_navy_warehouse.glb below

    # Tunnel 2: Seaplane Underground Aircraft Storage Cavern — tucked strictly UNDER the 422..686u cliff
    # (Y = -13880..-12960) with 3 wide exits (South main doors, East Diesel Vault exit, SW Apron flank)
    # so Allies HQ can NEVER be spawn-camped and ZERO concrete sticks out of the hillside!
    mouth = portals["t2_cavern_mouth"]
    z_cav = mouth.floor
    # The large arch ends at its bulkhead's rear face. Recess that face 24 u
    # into the 32 u wall so the steel surround and concrete never share a plane.
    _, socket_y = mouth.xy(mouth.socket_depth, mouth.center)
    south_wall_y = socket_y + 24
    door_left, door_right = mouth.center - 128, mouth.center + 128
    z_t2_exit = portals["t2_exit"].floor
    world_brushes.extend(
        tunnel_room_with_doors(
            -9640, south_wall_y, -8760, -12960, z_cav, clear_h=200, wall_t=32,
            doors=[
                ("south", door_left, door_right, 168),  # 8 u reveal around the 240 x 160 frame
                ("east", -13320, -13120, 144),  # East Diesel Vault Flank Exit
                ("west", -13800, -13600, 144),  # SW Apron Flank Exit
            ],
            tex=TEX_CONCRETE_ALT,
        )
    )
    # East Diesel Vault flank drift (starts cleanly outside Cavern east wall at x=-8728!)
    world_brushes.extend(tunnel_box_segment(-8728, -13320, -7800, -13120, z_cav, 160, 24, open_ends="x"))
    world_brushes.extend(tunnel_box_segment(-7800, -13320, -7400, -13118, z_cav, 228, 24, open_ends="x"))
    # Transom bulkhead sealing the ceiling height step between flat vault (z=258) and stair chamber (z=326)
    world_brushes.append(box_brush(-7824, -13344, z_cav + 160 + 24, -7800, -13096, z_cav + 228 + 24, TEX_CONCRETE_ALT))
    world_brushes.extend(stairs_brushes_x(-7800, -7400, -13320, -13120, z_cav, z_t2_exit, 8, TEX_CONCRETE, inset_y=1.0))
    # SW Apron flank drift (ends at x=-9696 so its +24u east wall butt-joints Cavern's -32u west wall at -9672!)
    world_brushes.extend(
        tunnel_room_with_doors(
            -9960, -14064, -9696, -13600, z_cav, clear_h=144, wall_t=24,
            doors=[
                ("east", -13800, -13600, 144),
                ("south", -9918, -9762, 138),  # Recessed 4 u behind the basalt reveal
            ],
            tex=TEX_CONCRETE_ALT,
        )
    )

    # ------------------------------------------------------------------
    # 2. STAGE 1: OIL TANK FARM, DUBLON TOWN, HARBOR SEAWALL, NENENGUA AA
    # ------------------------------------------------------------------
    z_oil = site_z(-6400, -9600, 192.0)
    world_brushes.extend(manifold_brushes(z_oil))
    world_brushes.extend(harbor_quay_brushes())
    # Main Fuel Dock
    world_brushes.extend(pier_brushes(-3600, -11000, 288, 1600, 64, "fuel"))
    # 3 Oil Tank Farm Structures: 2 intact oil_tank_10000t + 1 bomb-breached walkable oil_tank_10000t_damaged
    # (placed as misc_gltf_prop below; concrete blast berms grounded directly to terrain)
    for tx, ty in ((-7100, -9800), (-5800, -9000), (-6400, -10400)):
        tz = ground_z(tx, ty, z_oil)
        world_brushes.append(box_brush(tx - 512, ty - 512, tz - 16, tx - 480, ty + 512, tz + 48, TEX_CONCRETE))
        world_brushes.append(box_brush(tx + 480, ty - 512, tz - 16, tx + 512, ty + 512, tz + 48, TEX_CONCRETE))

    # Dublon Town airstrip on the flat +96 town pad south of the shop houses.
    z_town = site_z(1400, -4800, 96.0)
    airstrip = (256.0, -5960.0, 3584.0, -5512.0)
    world_brushes.extend(airstrip_brushes(*airstrip, z_town))

    # 1928 Chuuk Civil Hospital (chuuk_civil_hospital.glb) & Truk Shinto Shrine Grand Staircase
    z_civil = site_z(6200, -1600, 224.0)
    z_shrine = site_z(9200, -2800, 480.0)
    world_brushes.extend(stairs_brushes_x(8000, 8700, -2864, -2736, ground_z(8000, -2800, 240.0), z_shrine, 16,
                                            TEX_STONE, uv="0 0 0 0.25 0.25"))

    for shop in SHOPS:
        world_brushes.extend(shop_details(shop, footprint_max_z(shop.x, shop.y, 160, 128)))
    world_brushes.extend(settlement_brushes(z_town, z_civil, z_shrine, ground_z))

    # Tunnel 5: Nenengua Road Seven Shelter Caves — embedded into the South (-Y) basalt cliff
    # embankment (y_road - 84) facing North (+Y, yaw=90): front timber arch sits flush with the
    # South road shoulder (dy = -26) with clear walkable interior while the basalt hood and rear
    # wall (dy = -84..-148) are buried cleanly inside the steep basalt cliff wall!
    cave_coords: list[tuple[float, float, float]] = []
    for i in range(7):
        t_cave = (i + 0.5) / 7.0
        cx_cave = 11750.0 + t_cave * 2250.0
        # Exact road centerline along (11600,-2200) -> (12900,-1700) -> (14200,-1400)
        if cx_cave <= 12900.0:
            u = (cx_cave - 11600.0) / 1300.0
            cy_road = -2200.0 + u * 500.0
        else:
            u = (cx_cave - 12900.0) / 1300.0
            cy_road = -1700.0 + u * 300.0
        cz_road = ground_z(cx_cave, cy_road, 700 + i * 58)
        cz_cave = cz_road - 4.0
        # Walk south from road centerline to find the exact foot of the basalt cliff embankment
        # so every shelter mouth sits flush with the cliff toe along road bends while its rear is
        # deeply embedded into solid basalt rock.
        y_toe = cy_road - 64.0
        for step_dy in range(40, 260, 4):
            if ground_z(cx_cave, cy_road - step_dy, cz_road) >= cz_road + 20.0:
                y_toe = cy_road - step_dy
                break
        cy_cave = y_toe - 44.0
        cave_coords.append((cx_cave, cy_cave, cz_cave))
        # Dark basalt rock back-wall inside each shelter alcove (buried inside the cliff embankment,
        # offset 4 u clear of cave_portal_basalt rear faces so zero coplanar Z-fighting!)
        world_brushes.append(
            box_brush(cx_cave - 76, cy_cave - 94, cz_cave - 12, cx_cave + 76, cy_cave - 66, cz_cave + 136, TEX_BASALT)
        )

    # Nenengua Hilltop 12.7 cm Type 89 AA Battery uses authored aa_gun_revetment.glb + gun_type89_127mm.glb below
    z_aa = site_z(15600, -1200, 1280.0)

    # ------------------------------------------------------------------
    # 3. STAGE 2: MWANON BAY, KUCHUA CAUSEWAY, 100M TUNNEL, RORO HQ, WEST COVE
    # ------------------------------------------------------------------
    # Kuchua Stone Causeway (Widened to 336 u: -1768..-1432 for tanks, trucks & amtracs; 1024u center gap)
    world_brushes.append(box_brush(-1768, 2150, -224, -1432, 5288, 80, TEX_STONE, top_tex=TEX_CONCRETE))
    world_brushes.append(box_brush(-1768, 6312, -224, -1432, 9600, 80, TEX_STONE, top_tex=TEX_CONCRETE))
    # Smooth 48u ramp up from north causeway deck (+80) onto 4th Fleet Gatehouse apron (+128)
    world_brushes.append(ramp_south_brush(-1768, -1432, 9600, 9840, 80, 128, 32, TEX_CONCRETE))
    # Stone wing walls close the road at the gatehouse. The low stepped
    # ends return towards the shore, leaving the two outside paths open.
    for side in (-1, 1):
        def across(d):
            return -1600 + side * d

        for start, end, height in ((134, 360, 232), (360, 540, 210), (540, 680, 190)):
            world_brushes.extend([
                box_brush(across(start), 10380, 88, across(end), 10420, height, TEX_STONE),
                box_brush(across(start), 10376, height, across(end), 10424, height + 8, TEX_CONCRETE),
                box_brush(across(end - 24), 10368, 88, across(end), 10432, height - 4, TEX_CONCRETE_ALT),
            ])
        world_brushes.append(box_brush(across(646), 10112, 60, across(678), 10380, 181, TEX_STONE))
        world_brushes.append(box_brush(across(643), 10112, 181, across(681), 10376, 187, TEX_CONCRETE))
    # Recess the supply point beside the through lane, beneath a rain shelter.
    world_brushes.extend(lean_to(-1940, 10540, 128, 232, 168))
    # Solid slipways on both sides of each abutment. The second plane
    # bevels the outer edge down into the water, so swimmers can also
    # climb out from the sides. Keep the middle of the boat channel clear.
    for x0, x1, side in ((-2088, -1768, (-48, 112)), (-1432, -1112, (112, -48))):
        for y in (4800, 6704):
            for start, end, south, north in ((y - 704, y, -192, 80), (y, y + 96, 80, 80),
                                             (y + 96, y + 800, 80, -192)):
                world_brushes.append(box_brush(x0, start, -224, x1, end, 80, TEX_STONE,
                                               top_plane=(south, north, south), side_slope=side))
    # Carry the first bay down to the seabed on both sides of the south head.
    # The inner 128 u stays level beside the sandbags. Bevel the outside down
    # to -192 too, so a swimmer approaching across the bank hits no vertical lip.
    for x0, x1, side in ((-2312, -1768, (-192, 164)), (-1432, -888, (164, -192))):
        for start, end, south, north in ((1952, 2150, 16, 80), (2150, 2728, 80, 80),
                                        (2728, 3272, 80, -192)):
            world_brushes.append(box_brush(x0, start, -224, x1, end, 80, TEX_STONE,
                                           top_plane=(south, north, south), side_slope=side))
    # Passing bays & waist-high sandbag cover along the Causeway — split into non-overlapping West/East wings!
    # (Zero overlapping Z=80 top faces with the center concrete roadbed -> ZERO bridge Z-fighting!)
    for py in (2600, 3400, 3936, 7664, 8200, 9000):
        if py != 2600:  # already supported by the slipways
            world_brushes.append(box_brush(-1832, py - 128, 64, -1768, py + 128, 80, TEX_STONE))
            world_brushes.append(box_brush(-1432, py - 128, 64, -1368, py + 128, 80, TEX_STONE))
        world_brushes.append(box_brush(-1832, py - 128, 80, -1808, py + 128, 120, TEX_SANDBAG))
        world_brushes.append(box_brush(-1392, py - 128, 80, -1368, py + 128, 120, TEX_SANDBAG))

    # Moorings of the Event #2 anti-boat boom (the boom itself is the sinking func_door in
    # section 7): a concrete deadman with a bollard on the south beach and a timber dolphin
    # at the open-water end, so neither end of the float line hangs in mid-air.
    boom = (11200.0, 1800.0, 5000.0)
    boom_x, boom_y0, boom_y1 = boom
    anchor_z = ground_z(boom_x, boom_y0 - 56)
    world_brushes.append(box_brush(boom_x - 48, boom_y0 - 96, anchor_z - 48, boom_x + 48, boom_y0 - 16, anchor_z + 32, TEX_CONCRETE))
    world_brushes.append(box_brush(boom_x - 10, boom_y0 - 66, anchor_z + 32, boom_x + 10, boom_y0 - 46, anchor_z + 56, TEX_METAL_DARK))
    for px, py in ((boom_x - 30, boom_y1 + 28), (boom_x + 30, boom_y1 + 28), (boom_x, boom_y1 + 76)):
        world_brushes.append(box_brush(px - 14, py - 14, -232, px + 14, py + 14, 72, TEX_WOOD))
    world_brushes.append(box_brush(boom_x - 50, boom_y1 + 8, 40, boom_x + 50, boom_y1 + 96, 52, TEX_PLANK))

    # Permanent stone and timber jetty heads for optional Bay Footbridges West & East
    world_brushes.append(box_brush(-6864, 4600, -128, -6736, 4900, 32, TEX_STONE))
    world_brushes.append(box_brush(-6864, 5500, -128, -6736, 5800, 32, TEX_STONE))
    world_brushes.append(box_brush(5136, 5800, -128, 5264, 6100, 32, TEX_WOOD, top_tex=TEX_BOARDS))
    world_brushes.append(box_brush(5136, 6700, -128, 5264, 7000, 32, TEX_WOOD, top_tex=TEX_BOARDS))

    # Tunnel 1: keep both galleries at their portal sockets. Only the recessed
    # generator hall can flood, so the water always meets a wall or an exit ramp.
    z_gallery = portals["t1_south"].floor
    hall_drop = 72
    z_hall = z_gallery - hall_drop
    world_brushes.extend(
        tunnel_room_with_doors(
            -4928, 888, -4672, 2512, z_hall, clear_h=144 + hall_drop, wall_t=24,
            doors=[
                ("east", 886, 1050, 140 + hall_drop),
                ("west", 2350, 2514, 140 + hall_drop),
            ],
            tex=TEX_CONCRETE_ALT,
        )
    )
    # Each landing spans the full doorway. Both ramps end before the hall fittings.
    for start, end, south, north in (
        (888, 1056, z_gallery, z_gallery),
        (1056, 1208, z_gallery, z_hall),
        (2192, 2344, z_hall, z_gallery),
        (2344, 2512, z_gallery, z_gallery),
    ):
        world_brushes.append(box_brush(-4928, start, z_hall - 8, -4672, end, z_gallery,
                                       TEX_CONCRETE_ALT, top_plane=(south, north, south)))
    # Outer concrete casings strictly OUTSIDE the GLB vault outer shell (±94 vs ±88, clear_h=164 > portal coping 160)
    # and butt-jointed against the outside of the central chamber walls (-4648 & -4952) -> ZERO sky-leaks, ZERO Z-fighting!
    world_brushes.extend(tunnel_box_segment(-4648, 874, -3840, 1062, z_gallery, 164, 24, open_ends="x", tex=TEX_CONCRETE_ALT, floor_drop=10.0))
    world_brushes.extend(tunnel_box_segment(-6016, 2338, -4952, 2526, z_gallery, 164, 24, open_ends="x", tex=TEX_CONCRETE_ALT, floor_drop=10.0))

    # Tunnel 3: Roro IJA 52nd Division Underground HQ — subterranean War Room with 3 real contour-matched exits!
    z_roro = portals["t3_east"].floor
    z_roro_west = portals["t3_west"].floor
    world_brushes.extend(
        tunnel_room_with_doors(
            -13700, 5360, -13032, 5840, z_roro, clear_h=128, wall_t=24,
            doors=[
                ("east", 5540, 5660, 120),       # East Main Entry to Roro Village (-12776, 5600, z=384)
                ("south", -13480, -13320, 128),  # South/SE Flank Drift to (-12416, 4440, z=324)
                ("west", 5504, 5696, 128),       # West Sea-Cove Flank Drift to (-14944, 5600, z=324)
            ],
            tex=TEX_STONE,
        )
    )
    # East Main Entry stone bunker casing (starts outside War Room east wall at x=-13008, clear_h=140 > 128)
    world_brushes.extend(tunnel_box_segment(-13008, 5504, -12840, 5696, z_roro, 140, 24, open_ends="x", tex=TEX_STONE, floor_drop=10.0))
    # SE Flank connector (ends at y=5312 so its +24u north wall butt-joints War Room's -24u south wall at 5336!)
    world_brushes.extend(
        tunnel_room_with_doors(
            -13480, 4352, -13320, 5312, z_roro_west, clear_h=188, wall_t=24,
            doors=[
                ("north", -13480, -13320, 188),
                ("east", 4352, 4528, 128),
            ],
            tex=TEX_STONE,
        )
    )
    # Stairs down from War Room south doorway (z=384) to SE Flank floor (z=324), inset 1 u from side walls
    for step_i in range(5):
        sy0 = 5112 + step_i * 40
        sy1 = sy0 + 40
        sz1 = z_roro_west + (step_i + 1) * (z_roro - z_roro_west) / 5.0
        world_brushes.append(box_brush(-13479, sy0, z_roro_west, -13321, sy1, sz1, TEX_STONE))
    # SE Flank east tube starts cleanly outside SE connector east wall at x=-13296
    world_brushes.extend(tunnel_box_segment(-13296, 4352, -12480, 4528, z_roro_west, 128, 24, open_ends="x", tex=TEX_STONE))
    # West Sea-Cove Flank drift + stairs down from z=384 to z=324 (ends cleanly outside War Room west wall at x=-13724)
    world_brushes.extend(tunnel_box_segment(-14880, 5504, -14100, 5696, z_roro_west, 128, 24, open_ends="x", tex=TEX_STONE))
    world_brushes.extend(tunnel_box_segment(-14100, 5504, -13724, 5696, z_roro_west, 188, 24, open_ends="x", tex=TEX_STONE))
    world_brushes.append(box_brush(-14124, 5480, z_roro_west + 128 + 24, -14100, 5720, z_roro_west + 188 + 24, TEX_STONE))
    world_brushes.extend(stairs_brushes_x(-14100, -13724, 5504, 5696, z_roro_west, z_roro, 5, TEX_STONE, inset_y=1.0))

    # West Submarine Cove Pier (360-degree West Sea boat flank!)
    world_brushes.extend(pier_brushes(-18200, 4200, 1400, 256, 64, "cove"))

    # ------------------------------------------------------------------
    # 4. STAGE 3: 4TH FLEET CITADEL, CIPHER HEIST & NAVAL HOSPITAL
    # ------------------------------------------------------------------
    z_hq = site_z(-2000, 13200, 256.0)

    # Mwanon Bay Signal Pier (Cipher Books Extraction Zone — accessible by foot, jeep & all 3 boat classes!)
    world_brushes.extend(pier_brushes(1400, 9800, 320, 1600, 72, "signal"))
    # Axis North Pier & Hospital Pier
    world_brushes.extend(pier_brushes(-4600, 12400, 288, 1500, 64, "north"))
    world_brushes.extend(pier_brushes(8600, 12600, 224, 1500, 64, "hospital"))

    # Tunnel 4: 4th Fleet Hilltop Air-Raid Bunker — flush South entry (-3600, 14304, z=512)
    # climbing cleanly up to flush Citadel plateau exit (-4312, 15820, z=720)
    z_t4 = portals["t4_south"].floor
    z_citadel = portals["t4_citadel_exit"].floor
    world_brushes.extend(
        tunnel_room_with_doors(
            -3700, 15664, -3500, 15920, z_t4, clear_h=144, wall_t=24,
            doors=[
                ("south", -3674, -3526, 134),
                ("west", 15720, 15900, 144),
            ],
            tex=TEX_CONCRETE_ALT,
        )
    )
    # Full-length outer concrete casing enclosing ALL 5 Tunnel 4 GLB vaults (y=14320..15640, right up
    # to the lower chamber south wall at y=15640, clear_h=164 > portal coping 160, width +-94 > vault +-88)
    # -> ZERO sky leaks through rectangular-to-arch spandrel corners and ZERO Z-fighting!
    world_brushes.extend(tunnel_box_segment(-3694, 14320, -3506, 15640, z_t4, 164, 24, open_ends="y", tex=TEX_CONCRETE_ALT, floor_drop=10.0))
    # Citadel stair tube (ends cleanly outside lower chamber west wall at x=-3724!)
    world_brushes.extend(tunnel_box_segment(-4232, 15720, -3724, 15900, z_t4, 344, 24, open_ends="x", tex=TEX_CONCRETE_ALT))
    # Transom bulkhead sealing the ceiling height step above lower chamber roof (z=680..880)
    world_brushes.append(box_brush(-3724, 15696, z_t4 + 144 + 24, -3700, 15924, z_t4 + 344 + 24, TEX_CONCRETE_ALT))
    world_brushes.extend(stairs_brushes_x(-4232, -3724, 15720, 15900, z_citadel, z_t4, 14, TEX_CONCRETE, inset_y=1.0))

    # 4th Fleet Naval Hospital uses 3x authored NIDS-blueprint ijn_hospital_ward.glb below
    z_hosp = site_z(10400, 15200, 320.0)

    track, carts = depot_siding(ground_z)
    world_brushes.extend(track)

    # NE Shoreline Concrete Pillbox (rear wall is func_explosive destroyed by Event #7!)
    z_pb = site_z(15200, 17800, 96.0)
    world_brushes.append(box_brush(15128, 17728, z_pb, 15272, 17872, z_pb + 16, TEX_CONCRETE))
    world_brushes.append(box_brush(15128, 17728, z_pb + 88, 15272, 17872, z_pb + 104, TEX_CONCRETE))
    world_brushes.append(box_brush(15128, 17854, z_pb + 16, 15272, 17872, z_pb + 88, TEX_CONCRETE))  # North sea face
    world_brushes.append(box_brush(15254, 17728, z_pb + 16, 15272, 17854, z_pb + 88, TEX_CONCRETE))  # East face

    # ------------------------------------------------------------------
    # Existing wharves terminate in open water. Taper their landward ends onto
    # the raised shore sockets, retaining the sea ends and all boat clearances.
    for x, y0, y1, z, half in ((-3600, -10200, -9446, 64, 94), (1400, 10600, 11104, 72, 114),
                                (-4600, 13150, 13484, 64, 104), (8600, 13350, 13774, 64, 76)):
        world_brushes.append(box_brush(x - half, y0, z - 22, x + half, y1, z, TEX_BOARDS))
        for y in range(y0 + 96, y1 - 24, 228):
            for u in (x - half + 16, x + half - 16):
                world_brushes.append(box_brush(u - 11, y - 11, -224, u + 11, y + 11, z - 22, TEX_TEAK))
    world_brushes.append(box_brush(-17500, 4120, -16, -16960, 4280, 64, TEX_BOARDS,
                                   top_plane=(64, 64, 48)))
    # 5. Bridge the gap between each passage floor and the room's inner wall.
    # The aircraft portal slab ends at the recessed bulkhead.
    for x0, y0, x1, y1, z, tex in (
        (door_left, socket_y, door_right, south_wall_y, z_cav, TEX_CONCRETE_ALT),
        (-8760, -13320, -8728, -13120, z_cav, TEX_CONCRETE_ALT),
        (-9696, -13800, -9640, -13600, z_cav, TEX_CONCRETE_ALT),
        (-13480, 5312, -13320, 5360, z_roro, TEX_STONE),
        (-13320, 4352, -13296, 4528, z_roro_west, TEX_STONE),
        (-13724, 5504, -13700, 5696, z_roro, TEX_STONE),
        (-3724, 15720, -3700, 15900, z_t4, TEX_CONCRETE_ALT),
    ):
        world_brushes.append(box_brush(x0, y0, z - 24, x1, y1, z, tex))

    # 6. Terrain cutouts with basalt collars and retaining walls.
    cutout_entities: list[str] = []
    for portal in PORTALS:
        add_sealed_cutout(world_brushes, cutout_entities, portal, sampler)

    # Worldspawn entity (emitted AFTER anti-void cutout collars are appended to world_brushes!)
    entities.append(
        entity_block(
            {
                "classname": "worldspawn",
                "message": "Dublon Island",
                "sky": "textures/dublonisland/tropical_sky",
                "sun_direction": "-0.46 0.30 -0.835",
                "sun_color": "255 245 224",
                "sun_intensity": "3.2",
                "ambient_color": "56 76 92",
                "egw_command_map": "auto",
                "egw_defending_team": "axis",
                "egw_win_objectives": "citadel_bunker_collapse;hospital_munitions_dump;cipher_extraction",
            },
            brushes=world_brushes,
            comment="Worldspawn: Dublon Island permanent docks, ramps, causeway, anti-void collars & 5 tunnels",
        )
    )
    entities.extend(cutout_entities)
    # Subterranean lighting probes inside main tunnels
    probes = [
        ("probe_t1_comms", -6200, 900, z_hall, -3400, 2500, z_gallery + 160),
        ("probe_t2_cavern", -9960, -14000, z_cav, -7000, -12960, z_cav + 220),
        ("probe_t3_roro", -14520, 4360, z_roro_west, -12200, 5840, z_roro + 144),
        ("probe_t4_citadel", -4400, 14600, z_t4, -3400, 15920, 864),
    ]
    for name, x0, y0, z0, x1, y1, z1 in probes:
        entities.append(
            entity_block(
                {"classname": "func_interior_probe", "targetname": name},
                brushes=[box_brush(x0, y0, z0, x1, y1, z1, TEX_TRIGGER)],
            )
        )

    # ------------------------------------------------------------------
    # 5b. MODULAR SUBTERRANEAN TUNNEL KIT PROPS (Batch 2B misc_gltf_prop)
    # ------------------------------------------------------------------
    def add_prop(model: str, x: float, y: float, z: float, yaw: float = 0.0, lod1_dist: float = 2048.0, occluder: bool = True) -> None:
        lod1 = model.replace(".glb", "_lod1.glb")
        props: dict[str, object] = {
            "classname": "misc_gltf_prop",
            "model": model,
            "lod1_model": lod1,
            "lod1_dist": fmt(lod1_dist),
            "origin": f"{fmt(x)} {fmt(y)} {fmt(z)}",
            "angle": fmt(yaw),
        }
        if occluder:
            props["gameplay_occluder"] = "1"
        entities.append(entity_block(props))

    def add_portal(name: str) -> None:
        portal = portals[name]
        add_prop(f"models/dublonisland/tunnels/{portal.model}.glb",
                 portal.x, portal.y, portal.floor, yaw=portal.yaw,
                 lod1_dist=4096 if portal.model == LARGE else 2048)

    # Tunnel 1 (100m Comms Tunnel): South & North algae-stained portals right at the hillside foot,
    # freestanding exterior blast baffles with full walk-around clearance, and exact socket-to-socket vaults
    add_portal("t1_south")
    add_prop("models/dublonisland/tunnels/tunnel_blast_baffle.glb", -3600, 968, z_gallery, yaw=0)
    for vx in (-4032, -4288, -4544):
        add_prop("models/dublonisland/tunnels/tunnel_vault_straight.glb", vx, 968, z_gallery, yaw=0)
    for vx in (-5056, -5312, -5568, -5824):
        add_prop("models/dublonisland/tunnels/tunnel_vault_straight.glb", vx, 2432, z_gallery, yaw=0)
    add_prop("models/dublonisland/tunnels/tunnel_blast_baffle.glb", -6256, 2432, z_gallery, yaw=180)
    add_portal("t1_north")

    # Tunnel 2: aircraft cavern and diesel vault.
    add_portal("t2_cavern_mouth")
    add_prop("models/dublonisland/tunnels/underground_fuel_tank.glb", -8320, -13172, z_cav + 1.5, yaw=0)
    add_prop("models/dublonisland/tunnels/underground_fuel_tank.glb", -8000, -13172, z_cav + 1.5, yaw=0)
    add_portal("t2_exit")
    add_portal("t2_west_mouth")

    # Tunnel 3: the 192-unit drift fits between the War Room and the east portal.
    add_portal("t3_east")
    add_prop("models/dublonisland/tunnels/cave_drift_straight.glb", -12936, 5600, z_roro, yaw=0)
    add_portal("t3_se")
    add_portal("t3_west")

    # Tunnel 4: citadel gallery.
    add_portal("t4_south")
    for vy in (14512, 14768, 15024, 15280, 15536):
        add_prop("models/dublonisland/tunnels/tunnel_vault_straight.glb", -3600, vy, z_t4, yaw=90)
    add_portal("t4_citadel_exit")

    # Tunnel 5 (Nenengua Road Seven Shelter Caves): embedded into UPHILL (-Y) cliff facing North (+Y, yaw=90)
    for cx_cave, cy_cave, cz_cave in cave_coords:
        add_prop("models/dublonisland/tunnels/cave_portal_basalt.glb", cx_cave, cy_cave, cz_cave, yaw=90)

    # Naturalize tunnel portal hillsides with flanking volcanic basalt rock outcrops tucked along
    # the cliff toes on both sides of every portal headwall (clear of concrete casings & openings!)
    portal_rocks = [
        # Tunnel 1 South & North
        (-3824, 968 - 208, z_gallery - 24, 25), (-3824, 968 + 208, z_gallery - 24, 145),
        (-6032, 2432 - 208, z_gallery - 24, 60), (-6032, 2432 + 208, z_gallery - 24, 210),
        # Tunnel 2 Diesel Exit & SW Flank
        (-7320, -13220 - 208, z_t2_exit - 24, 15), (-7320, -13220 + 208, z_t2_exit - 24, 190),
        (-9840 - 208, -14180, z_cav - 24, 80), (-9840 + 208, -14180, z_cav - 24, 270),
        # Tunnel 3 Roro East, SE, West
        (-12772, 5600 - 200, z_roro - 24, 35), (-12772, 5600 + 200, z_roro - 24, 165),
        (-12416, 4440 - 200, z_roro_west - 24, 40), (-12416, 4440 + 200, z_roro_west - 24, 200),
        (-14944, 5600 - 200, z_roro_west - 24, 15), (-14944, 5600 + 200, z_roro_west - 24, 175),
        # Tunnel 4 Citadel South & Citadel Top
        (-3600 - 208, 14304, z_t4 - 24, 50), (-3600 + 208, 14304, z_t4 - 24, 230),
        (-4312, 15820 - 208, z_citadel - 24, 10), (-4312, 15820 + 208, z_citadel - 24, 170),
    ]
    for rx, ry, rz, ryaw in portal_rocks:
        add_prop("models/dublonisland/foliage/basalt_outcrop_cliff.glb", rx, ry, rz, yaw=ryaw, lod1_dist=3584)

    # ------------------------------------------------------------------
    # 5c. BATCH 3B MILITARY FORTIFICATIONS & LANDMARK STRUCTURES (DIRECT TERRAIN GROUNDING)
    # ------------------------------------------------------------------
    # Oil Tank Farm: 2 intact 10,000-ton tanks + 1 bomb-breached walkable damaged tank
    add_prop("models/dublonisland/props/oil_tank_10000t.glb", -7100, -9800, footprint_min_z(-7100, -9800, 360, 360, z_oil), yaw=0, lod1_dist=4096)
    add_prop("models/dublonisland/props/oil_tank_10000t.glb", -5800, -9000, footprint_min_z(-5800, -9000, 360, 360, z_oil), yaw=120, lod1_dist=4096)
    add_prop("models/dublonisland/props/oil_tank_10000t_damaged.glb", -6200, -10680, footprint_min_z(-6200, -10680, 360, 360, z_oil), yaw=30, lod1_dist=4096)

    # Nenengua 12.7 cm Type 89 AA Battery: 4 circular concrete gun revetments + 3 twin 12.7 cm mounts (1 authentic empty pit)
    aa_pits = [
        (15100, -1500, 225, True),
        (15600, -1500, 250, True),
        (15100, -800, 180, True),
        (15600, -800, 135, False),
    ]
    for gx, gy, gyaw, has_gun in aa_pits:
        gz = footprint_min_z(gx, gy, 150, 150, z_aa)
        add_prop("models/dublonisland/props/aa_gun_revetment.glb", gx, gy, gz, yaw=gyaw, lod1_dist=3584)
        if has_gun:
            # Gun sits on the recessed steel pit ring at gz - 12 per Batch 3B spec
            add_prop("models/dublonisland/props/gun_type89_127mm.glb", gx, gy, gz - 12, yaw=gyaw, lod1_dist=3072)

    # Coastal IJN Concrete Pillboxes guarding strategic landing beaches, piers & approaches
    # (All verified on dry shoreline bluffs with pz >= 20 u — never submerged on seabed!)
    # Leave room between the rear doors and wing walls. Aim the +X slits
    # down the causeway, converging near the north end of the vehicle lane.
    gatehouse_pillboxes = [(-1870, 10190, 290), (-1330, 10190, 250)]
    shelf_guns = []
    pillboxes = [
        (-5700, -16200, 270),   # Seaplane East Shoreline bluff
        (4850, -5570, 225),     # Dublon Harbor Seawall west flank
        (5560, -5180, 315),     # Dublon Harbor Seawall east flank
        *gatehouse_pillboxes,
        (-16900, 4400, 180),    # West Submarine Cove dry shoreline bluff
        (8900, 14000, 225),     # Hospital Pier dry shoreline bluff
        (-4900, 13800, 270),    # Axis North Pier dry shoreline bluff
    ]
    for px, py, pyaw in pillboxes:
        armed = (px, py, pyaw) in gatehouse_pillboxes
        radius = 102 if armed else 72  # enclose the rotated 144 u square
        pz = footprint_max_z(px, py, radius, radius, 64.0)
        if armed:
            # build_military.pillbox_boxes: floor +6, front shelf at X=40..54.
            a = math.radians(pyaw)
            shelf_guns.append((px + 47 * math.cos(a), py + 47 * math.sin(a), pz + 6, pyaw))
        assert pz >= 20.0, f"Pillbox at ({px}, {py}) would be submerged/wet at z={pz:.1f}"
        add_prop("models/dublonisland/props/ijn_pillbox.glb", px, py, pz, yaw=pyaw, lod1_dist=3072)

    # The crane swings over the berth. Keep its foot out of the lane and both ladder exits.
    for model, x, y, z, yaw in (
        ("wharf_crane_10t", 5872, -6410, 68, 180),
        ("sentry_box", 5440, -5512, 68, 180),
        ("supply_crate", 5644, -5560, 68, 0),
        ("supply_crate", 5578, -5560, 68, 0),
        ("burlap_sack_stack", 5640, -5624, 68, 8),
        ("sake_barrel_stack", 5008, -5800, 68, 0),
        ("burlap_sack_stack", 5288, -6656, 68, 90),
        ("supply_crate", 5280, -6720, 68, 95),
        ("sign_board_keep_out", 5332, -5280, ground_z(5332, -5280), 90),
        ("handcart_rearcar", 5250, -5940, 68, 270),
        ("fuel_drum_cluster", 5160, -6480, 68, 90),
        ("utility_pole", 5910, -7112, 68, 0),
    ):
        add_prop(f"models/dublonisland/props/{model}.glb", x, y, z, yaw=yaw)

    add_prop("models/dublonisland/props/handcart_rearcar.glb", 13100, 17040,
             ground_z(13100, 17040), yaw=90)
    add_prop("models/dublonisland/props/fuel_drum_cluster.glb", 13236, 17040,
             ground_z(13236, 17040))

    # Tactical Military Dressing (grounded directly to terrain/decks!)
    add_prop("models/dublonisland/props/radio_mast.glb", -1450, 1050, ground_z(-1450, 1050, 256), yaw=0, lod1_dist=4096)
    add_prop("models/dublonisland/props/radio_mast.glb", -560, 1050, ground_z(-560, 1050, 256), yaw=45, lod1_dist=4096)
    add_prop("models/dublonisland/props/field_generator.glb", -4692, 1700, z_hall, yaw=90, lod1_dist=2048)
    add_prop("models/dublonisland/props/field_generator.glb", 15900, -1400, ground_z(15900, -1400, z_aa), yaw=0, lod1_dist=2048)
    for cx, cy, cyaw in (
        (-10600, -15500, 0),
        (15350, -1150, 90),
        (-11500, 5500, 45),
        (-4800, 16600, 0),
    ):
        add_prop("models/dublonisland/props/camo_net_canopy.glb", cx, cy, ground_z(cx, cy, 64.0), yaw=cyaw, lod1_dist=3072)
    for sx, sy, deck_z, syaw in (
        (-8640, -18200, 66.0, 0), (-4720, -17660, 64.0, 90),
        (-3700, -10780, 64.0, 45), (1200, -5200, None, 0),
        (1800, -5200, None, 90), (-11600, 6000, None, 30),
        (1280, 9470, 72.0, 0), (10400, 15000, None, 45),
    ):
        sz = deck_z if deck_z is not None else ground_z(sx, sy, 64.0)
        sz_d = deck_z if deck_z is not None else ground_z(sx + 72, sy + 24, sz)
        add_prop("models/dublonisland/props/supply_crate.glb", sx, sy, sz, yaw=syaw, lod1_dist=2048)
        add_prop("models/dublonisland/props/fuel_drum.glb", sx + 72, sy + 24, sz_d, yaw=syaw, lod1_dist=2048)

    # ------------------------------------------------------------------
    # 5d. BATCH 4A & 4B ENTERABLE SIGNATURE BUILDINGS & MARITIME PROPS (MAX-Z GROUNDED!)
    # Every enterable building has a -32 u solid foundation skirt and +16..+24 u raised floor:
    # placing at footprint_max_z ensures terrain NEVER pokes through a floor while the skirt seals slopes!
    # ------------------------------------------------------------------
    def add_building(model: str, bx: float, by: float, hx: float, hy: float, yaw: float = 0.0, lod1_dist: float = 4096.0) -> float:
        bz = footprint_max_z(bx, by, hx, hy, 64.0)
        add_prop(model, bx, by, bz, yaw=yaw, lod1_dist=lod1_dist)
        return bz

    def add_interior(
        bx: float,
        by: float,
        bz: float,
        byaw: float,
        floor_offset: float,
        items: list[tuple[str, float, float, float]],
    ) -> None:
        """Place interior props in building-local `(lx, ly, lyaw)` coordinates rotated by `byaw`."""
        rad = math.radians(byaw)
        c, s = math.cos(rad), math.sin(rad)
        for prop_name, lx, ly, lyaw in items:
            wx = bx + lx * c - ly * s
            wy = by + lx * s + ly * c
            wz = bz + floor_offset
            add_prop(
                f"models/dublonisland/props/{prop_name}.glb",
                wx, wy, wz,
                yaw=(byaw + lyaw) % 360.0,
                lod1_dist=1536.0,
                occluder=False,
            )

    # Interior furniture layouts per enterable building archetype (placed strictly in open bays
    # clear of built-in placeholder boxes, partition walls, doors & stairs -> ZERO overlap!)
    SEAPLANE_HQ_INT = [
        ("ijn_map_table", 110, 20, 0),
        ("tunnel_switchboard_desk", -156, 150, 180),
        ("officer_desk_set", 110, -28, 0),
        ("filing_cabinet_steel", -252, 48, 90),
        ("bunker_bunk_bed", -206, -42, 0),
    ]
    HOSPITAL_WARD_INT = [
        # Open east end bay + south-side west rooms (clear of built-in sick-bay cots & north desks)
        ("medicine_cabinet", 430, 0, 270),
        ("medical_screen", 170, 0, 90),
        ("medical_screen", 310, 0, 90),
        ("medicine_cabinet", -124, -114, 0),
        ("officer_desk_set", -256, -80, 0),
        ("wooden_shelving_goods", -392, -114, 0),
        ("bunker_bunk_bed", -392, -58, 0),
    ]
    CIVIL_HOSPITAL_INT = [
        ("medicine_cabinet", -104, 128, 180),
        ("wooden_shelving_goods", 160, -16, 0),
        ("medical_screen", -220, 44, 0),
        ("medical_screen", 220, 44, 0),
        ("officer_desk_set", -240, 8, 0),
        ("operating_table", 298, 16, 0),  # east wing is the operating room
    ]
    WAREHOUSE_INT = [
        ("workshop_bench", -320, 122, 180),  # clear of the personnel door at x = -200
        ("wooden_shelving_goods", -40, 128, 180),
        ("wooden_shelving_goods", 110, 128, 180),
        ("burlap_sack_stack", -120, -100, 15),
        ("burlap_sack_stack", 240, -100, 90),
        ("supply_crate", 0, -100, 0),
    ]
    # The open bay right of the counter leads to both the stairs and back
    # door. Upstairs, keep the east landing and central balcony route open.
    shop_rooms = {
        "grocer": ([("burlap_sack_stack", -112, -38, 0)],
                   [("wooden_shelving_goods", -108, 105, 0),
                    ("hospital_iron_bed", -126, 4, 90)]),
        "post": ([("filing_cabinet_steel", -134, -45, 0)],
                 [("tunnel_switchboard_desk", -99, 96, 0),
                  ("filing_cabinet_steel", 40, 99, 0)]),
        "dispensary": ([("medicine_cabinet", -139, -40, 90)],
                       [("hospital_iron_bed", -100, 86, 0),
                        ("medical_screen", -99, 44, 0),
                        ("medicine_cabinet", 45, 105, 0)]),
        "repair": ([("burlap_sack_stack", -113, -34, 0)],
                   [("workshop_bench", -94, 98, 0),
                    ("wooden_shelving_goods", -137, -14, 90)]),
        "lodging": ([("filing_cabinet_steel", -134, -36, 90)],
                    [("hospital_iron_bed", -108, 96, 0),
                     ("hospital_iron_bed", -108, -42, 0),
                     ("medical_screen", -108, 2, 0)]),
        "cove": ([("burlap_sack_stack", -108, -34, 0)],
                 [("officer_desk_set", -94, 92, 0), ("bunker_bunk_bed", 12, 90, 0)]),
    }

    def add_shop(shop: Shop):
        bz = add_building("models/dublonisland/buildings/jp_shop_house.glb",
                          shop.x, shop.y, 160, 128, yaw=shop.yaw, lod1_dist=3584)
        for level, items in zip((16, 132), shop_rooms[shop.use], strict=True):
            add_interior(shop.x, shop.y, bz, shop.yaw, level, items)
        for level, items in set_dressing.shop_frontage(shop.use):
            add_interior(shop.x, shop.y, bz, shop.yaw, level, items)

    SCHOOL_INT = [
        ("officer_desk_set", 0, 72, 180),
        ("wooden_shelving_goods", -248, 98, 180),
        ("wooden_shelving_goods", 248, 98, 180),
        ("filing_cabinet_steel", -180, 100, 180),
    ]
    CHURCH_INT = [
        ("wooden_shelving_goods", 136, -96, 0),
        ("wooden_shelving_goods", 136, 96, 180),
        ("officer_desk_set", -104, -64, 0),
    ]
    HQ_4TH_FLEET_G_INT = [
        ("ijn_map_table", -24, 0, 0),
        ("tunnel_switchboard_desk", -268, 80, 180),
        ("filing_cabinet_steel", -316, -64, 90),
        ("officer_desk_set", 248, -60, 0),
        ("wooden_shelving_goods", 248, 92, 180),
    ]
    HQ_4TH_FLEET_F2_INT = [
        ("tunnel_switchboard_desk", -268, 72, 180),
        ("filing_cabinet_steel", 312, -64, 270),
        ("ijn_map_table", -116, -24, 0),
        ("officer_desk_set", 252, -72, 0),
    ]

    # Nukan Seaplane Base (Allies HQ): Seaplane HQ + Assembly Hangar + Wharf Crane + Wrecked Jake Floatplane
    bz = add_building("models/dublonisland/buildings/ijn_seaplane_hq.glb", -11600, -16200, 200, 290, yaw=90)
    add_interior(-11600, -16200, bz, 90, 24.0, SEAPLANE_HQ_INT + set_dressing.HQ_BLOCK_EXTRA["seaplane"])
    bz = add_building("models/dublonisland/buildings/jp_navy_warehouse.glb", -6800, -16200, 384, 160, yaw=0)
    add_interior(-6800, -16200, bz, 0, 16.0, set_dressing.HANGAR_INT)
    add_prop("models/dublonisland/props/wharf_crane_10t.glb", -4600, -18500, 64, yaw=180, lod1_dist=4096)
    add_prop("models/dublonisland/props/seaplane_wreck_jake.glb", -8800, -16750, ground_z(-8800, -16750, z_apron), yaw=35, lod1_dist=3584)

    # Dublon Town & Kinchubu Naval Waterfront: Shop Houses, Warehouses, School & Catholic Church
    for shop in SHOPS:
        add_shop(shop)
    bz = add_building("models/dublonisland/buildings/jp_school_municipal.glb", 0, -4600, 320, 144, yaw=0)
    add_interior(0, -4600, bz, 0, 24.0, SCHOOL_INT)
    bz = add_building("models/dublonisland/buildings/dublon_catholic_church.glb", 3000, -4800, 256, 144, yaw=0)
    add_interior(3000, -4800, bz, 0, 16.0, CHURCH_INT)
    bz = add_building("models/dublonisland/buildings/jp_navy_warehouse.glb", 3600, -5220, 384, 160, yaw=0)
    add_interior(3600, -5220, bz, 0, 16.0, WAREHOUSE_INT)

    # 1928 Chuuk Civil Hospital + Gate Pillars + Truk Shinto Shrine + Torii Gate + Stone Lanterns
    bz = add_building("models/dublonisland/buildings/chuuk_civil_hospital.glb", 6200, -1600, 384, 176, yaw=0)
    add_interior(6200, -1600, bz, 0, 16.0, CIVIL_HOSPITAL_INT)
    add_prop("models/dublonisland/props/jp_gate_pillars.glb", 6200, -2060, footprint_min_z(6200, -2060, 144, 24, z_civil), yaw=0, lod1_dist=3072)
    bz = add_building("models/dublonisland/buildings/truk_shinto_shrine.glb", 9200, -2800, 144, 120, yaw=270)
    # Offering box on the veranda floor beside the doorway (the 96 u door bay stays clear).
    add_interior(9200, -2800, bz, 270, 24.0, [("shrine_offering_box", -77, -58, 270)])
    add_prop("models/dublonisland/buildings/truk_torii_gate.glb", 8780, -2800, footprint_min_z(8780, -2800, 24, 80, z_shrine), yaw=90, lod1_dist=3584)
    for ly in (-2888, -2712):
        add_prop("models/dublonisland/props/shrine_stone_lantern.glb", 8940, ly, ground_z(8940, ly, z_shrine), yaw=0, lod1_dist=2560, occluder=False)

    # Set merchandise, maintenance and cargo against the edges of each working
    # area. Heights here are actual floors or local contact points, never sea level.
    for stem, x, y, yaw in (
        ("workshop_bench", 524, -6150, 0), ("fuel_drum", 604, -6126, 0),
        ("supply_crate", 3418, -6094, 12), ("burlap_sack_stack", 3520, -6140, 90),
        ("jp_shop_counter", 693, -4588, 0), ("burlap_sack_stack", 491, -4570, 12),
        ("wooden_shelving_goods", 1490, -4172, 0), ("supply_crate", 1525, -4230, 6),
        ("burlap_sack_stack", 1952, -3884, 20), ("supply_crate", 470, -5060, 24),
        ("workshop_bench", 3900, -4994, 180), ("supply_crate", 3750, -4978, 0),
        ("supply_crate", 3680, -4984, 8), ("fuel_drum", 3950, -5460, 180),
        ("church_pew_bench", 2840, -5018, 180),
        ("church_pew_bench", 5900, -2004, 0), ("church_pew_bench", 6480, -2004, 0),
        ("burlap_sack_stack", -12128, 6010, 15), ("supply_crate", -10910, 5580, 90),
    ):
        add_prop(f"models/dublonisland/props/{stem}.glb", x, y, ground_z(x, y), yaw=yaw)
    for stem, x, y, z, yaw in (
        ("supply_crate", -4420, 12316, 64, 90), ("supply_crate", -4410, 12390, 64, 85),
        ("burlap_sack_stack", -4396, 12478, 64, 25), ("fuel_drum", -3690, -11540, 64, 0),
        ("burlap_sack_stack", -17940, 4120, 64, 5), ("supply_crate", -3660, -18152, 64, 15),
        ("workshop_bench", -8510, -18032, 66, 90),
    ):
        add_prop(f"models/dublonisland/props/{stem}.glb", x, y, z, yaw=yaw)

    # Frame the shrine, churchyard and gardens with mixed-age groups, leaving door
    # sightlines, courtyard spawns and the processional axis open.
    for x, y, yaw in ((9060, -2500, 28), (9420, -3080, 121), (9510, -2600, 212),
                      (5770, -1410, 32), (6600, -1370, 147), (3340, -4750, 109),
                      (226, -4010, 252), (1700, -3660, 85), (-2320, 13620, 181)):
        add_prop("models/dublonisland/foliage/tree_breadfruit.glb", x, y, ground_z(x, y) - 12,
                 yaw=yaw, lod1_dist=3328)
    for i, (x, y) in enumerate(((9030, -2580), (9100, -3060), (9280, -3030), (9470, -2520),
                                (5820, -1910), (5910, -1880), (6520, -1880), (6610, -1950),
                                (2770, -4958), (2910, -4960), (3130, -4628), (3220, -4680),
                                (485, -4130), (342, -4220), (1130, -3930), (1670, -3970),
                                (2340, -4150), (2060, -4180), (1100, -5310), (2420, -5300),
                                (9670, 15360), (10920, 15370), (-2230, 12890), (-1630, 12896))):
        add_prop("models/dublonisland/foliage/tropical_bush_hibiscus.glb", x, y,
                 ground_z(x, y) - 7, yaw=(i * 137) % 360, occluder=False)

    # Comms Ridge Concrete Admin Bunker & Roro IJA 52nd Div HQ Village Compound
    bz = add_building("models/dublonisland/buildings/ijn_seaplane_hq.glb", -1000, 1280, 288, 192, yaw=0)
    add_interior(-1000, 1280, bz, 0, 24.0, SEAPLANE_HQ_INT + set_dressing.HQ_BLOCK_EXTRA["comms"])
    add_shop(Shop("cove", -11800, 6360, 0))
    bz = add_building("models/dublonisland/buildings/jp_navy_warehouse.glb", -11150, 5800, 160, 384, yaw=90)
    add_interior(-11150, 5800, bz, 90, 16.0, WAREHOUSE_INT)

    # 4th Fleet Naval HQ (2-story Cipher Books landmark) + Gate Pillars + Axis Citadel Command Block
    z_hq_actual = add_building("models/dublonisland/buildings/ijn_4th_fleet_hq.glb", -2000, 13200, 416, 224, yaw=0)
    add_interior(-2000, 13200, z_hq_actual, 0, 16.0, HQ_4TH_FLEET_G_INT + set_dressing.FLEET_HQ_G_EXTRA)
    add_interior(-2000, 13200, z_hq_actual, 0, 144.0, HQ_4TH_FLEET_F2_INT + set_dressing.FLEET_HQ_F2_EXTRA)
    add_prop("models/dublonisland/props/jp_gate_pillars.glb", -1600, 10680, footprint_min_z(-1600, 10680, 144, 24, 128), yaw=0, lod1_dist=3072)
    bz = add_building("models/dublonisland/buildings/ijn_seaplane_hq.glb", -4400, 18000, 288, 192, yaw=0)
    add_interior(-4400, 18000, bz, 0, 24.0, SEAPLANE_HQ_INT + set_dressing.HQ_BLOCK_EXTRA["citadel"])

    # 4th Fleet Naval Hospital: 3x NIDS Blueprint Enterable Ward Pavilions
    for hx, hy, hyaw in ((9800, 15650, 0), (10950, 15650, 0), (10400, 14650, 0)):
        bz = add_building("models/dublonisland/buildings/ijn_hospital_ward.glb", hx, hy, 512, 200, yaw=hyaw)
        add_interior(hx, hy, bz, hyaw, 24.0, HOSPITAL_WARD_INT)

    # Subterranean Tunnel Interiors (Comms Tunnel switchboards, Roro War Room, Cavern workshop, Citadel bunks)
    tunnel_interiors = [
        ("tunnel_switchboard_desk", -4908, 1480, z_hall, 90),
        ("tunnel_switchboard_desk", -4908, 2120, z_hall, 90),
        ("ijn_map_table", -13360, 5780, z_roro, 0),  # Clear of the destructible HQ pillars.
        ("tunnel_switchboard_desk", -13580, 5780, z_roro, 180),
        ("bunker_bunk_bed", -13610, 5440, z_roro, 0),
        ("workshop_bench", -9560, -13120, z_cav, 90),
        ("wooden_shelving_goods", -8840, -13040, z_cav, 180),
        ("bunker_bunk_bed", -3550, 15840, z_t4, 270),
    ]
    for pname, tx, ty, tz, tyaw in tunnel_interiors:
        add_prop(f"models/dublonisland/props/{pname}.glb", tx, ty, tz, yaw=tyaw, lod1_dist=1536, occluder=False)

    # ------------------------------------------------------------------
    # 6. ALL 3 STAGES: OBJECTIVES, CAPTURE FLAGS, CARRYABLES & DROPOFF
    # ------------------------------------------------------------------
    s1_reqs = "oil_tank_inferno;seawall_breach;aa_battery_sabotage"
    s2_reqs = "causeway_gatehouse;roro_hq_collapse"

    # Local-space boxes are rotated by the objective yaw, like the two GLB variants.
    # The walking surface is 72 above the origin, flush with both +32 landings.
    footbridge = {
        "classname": "egw_objective",
        "angle": "90",
        "kind": "constructible",
        "team": "allies",
        "rebuildable": "1",
        "effect": "bridge",
        "radius": "256",
        "build_time_ms": "10000",
        "model_built": "models/dublonisland/props/assault_footbridge.glb",
        "model_unbuilt": "models/dublonisland/props/assault_footbridge_unbuilt.glb",
        "solid_boxes": "-300 -48 58 300 48 72;-300 42 72 300 48 110;-300 -48 72 300 -42 110",
        "solid_boxes_unbuilt": ("-300 -48 54 -230 48 72;230 -48 54 300 48 72;"
                                 "-287 -28 72 -243 28 122;243 -28 72 287 28 122"),
    }
    objectives: list[dict[str, object]] = [
        # Stage 1 (3 parallel destructibles)
        {
            "classname": "egw_objective",
            "objective_id": "oil_tank_inferno",
            "objective_name": "10,000-Ton Oil Tank Manifold",
            "hud_label": "Oil manifold",
            "origin": f"-6000 -9600 {fmt(ground_z(-6000, -9600, z_oil))}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "model_built": "models/dublonisland/props/oil_depot_pumps.glb",
            "model_destroyed": "models/dublonisland/props/oil_depot_pumps_destroyed.glb",
            "solid_boxes": "-96 -64 0 96 64 96",
            "solid_boxes_destroyed": "-96 -64 0 96 64 40",
            "on_destroyed_target": "ev1_oil_relay",
            "announce_destroyed": "Allies have blown the 10,000-Ton Oil Tank Manifold!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "seawall_breach",
            "objective_name": "Dublon Harbor Seawall & Boom Gate",
            "hud_label": "Harbor gate",
            "origin": "5200 -5400 64",
            "model_built": "models/dublonisland/props/harbor_seawall_gate.glb",
            "model_destroyed": "models/dublonisland/props/harbor_seawall_gate_wreck.glb",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "solid_boxes": "-128 -32 0 128 32 128",
            "on_destroyed_target": "ev2_boom_relay",
            "announce_destroyed": "Allies breached the Harbor Seawall — the anti-boat boom chains are sinking!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "aa_battery_sabotage",
            "objective_name": "Nenengua 12.7cm AA Fire-Control & Magazine",
            "hud_label": "Nenengua battery",
            "origin": f"15900 -1000 {fmt(ground_z(15900, -1000, z_aa))}",
            "angle": "180",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "effect": "radar_intel",
            "radius": "192",
            "model_built": "models/dublonisland/props/aa_fire_control.glb",
            "model_destroyed": "models/dublonisland/props/aa_fire_control_destroyed.glb",
            "solid_boxes": "-96 -96 0 96 96 144",
            "solid_boxes_destroyed": "-96 -96 0 96 96 44",
            "on_destroyed_target": "ev3_aa_relay",
            "announce_destroyed": "Allies sabotaged the Nenengua 12.7cm AA Battery!",
        },
        # Stage 2 (Constructible bridges — buildable immediately with pliers from abutment staging crates!)
        {
            "classname": "egw_objective",
            "objective_id": "kuchua_causeway",
            "objective_name": "Kuchua Stone Causeway Center Span",
            "hud_label": "Kuchua causeway",
            "origin": "-1600 5800 80",
            "angle": "90",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "bridge",
            "radius": "320",
            "build_time_ms": "15000",
            "model_built": "models/dublonisland/props/kuchua_bridge_span.glb",
            "model_unbuilt": "models/dublonisland/props/kuchua_bridge_span_destroyed.glb",
            "model_destroyed": "models/dublonisland/props/kuchua_bridge_span_destroyed.glb",
            "solid_boxes": "-512 -168 -24 512 168 0;-512 -168 0 512 -152 36;-512 152 0 512 168 36",
            "solid_boxes_unbuilt": ("-512 72 0 -468 128 50;468 72 0 512 128 50;"
                                     "-512 -124 0 -468 -68 28;468 -124 0 512 -68 28"),
            "on_built_target": "kuchua_wreck",
            "on_destroyed_target": "kuchua_wreck",
            "announce_built": "Allies have rebuilt the Kuchua Stone Causeway span!",
            "announce_destroyed": "Axis engineers have blown the Kuchua Stone Causeway!",
        },
        {
            **footbridge,
            "objective_id": "bay_footbridge_w",
            "objective_name": "West Mangrove Footbridge",
            "hud_label": "West footbridge",
            "origin": "-6800 5200 -40",
            "announce_built": "West Mangrove Footbridge is open!",
            "announce_destroyed": "West Mangrove Footbridge is down. Engineers can rebuild it!",
        },
        {
            **footbridge,
            "objective_id": "bay_footbridge_e",
            "objective_name": "East Reef Footbridge",
            "hud_label": "East footbridge",
            "origin": "5200 6400 -40",
            "announce_built": "East Reef Footbridge is open!",
            "announce_destroyed": "East Reef Footbridge is down. Engineers can rebuild it!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "comms_sluice_valve",
            "objective_name": "100m Comms Tunnel Sea-Sluice Valve",
            "hud_label": "Tunnel sluice",
            "origin": f"-4800 1900 {fmt(z_hall)}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "satchel": "1",
            "radius": "160",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublonisland/props/comms_sluice_valve.glb",
            "model_destroyed": "models/dublonisland/props/comms_sluice_valve_destroyed.glb",
            "solid_boxes": "-48 -32 0 48 32 96",
            "on_destroyed_target": "ev4_flood_relay",
            "announce_destroyed": "Sluice breached! Generator hall floods in 4 seconds. Get to the ramps!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "causeway_gatehouse",
            "objective_name": "4th Fleet Stone Gatehouse",
            "hud_label": "Gatehouse",
            "origin": "-1600 10400 128",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublonisland/props/causeway_gatehouse.glb",
            "model_destroyed": "models/dublonisland/props/causeway_gatehouse_destroyed.glb",
            "solid_boxes": "-144 -32 0 144 32 128",
            "announce_destroyed": "Allies have breached the 4th Fleet Stone Gatehouse!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "roro_hq_collapse",
            "objective_name": "Roro IJA 52nd Div Underground HQ Pillars",
            "hud_label": "Roro HQ",
            "origin": f"-13400 5600 {fmt(z_roro)}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublonisland/props/roro_hq_pillars.glb",
            "model_destroyed": "models/dublonisland/props/roro_hq_pillars_destroyed.glb",
            "solid_boxes": "-64 -64 0 64 64 120",
            "on_destroyed_target": "ev5_roro_relay",
            "announce_destroyed": "Roro Underground HQ pillars blown — EVACUATE! Tunnel cave-in in 5 seconds!",
        },
        # Stage 3 (Win Objectives 1/3 and 2/3)
        {
            "classname": "egw_objective",
            "objective_id": "citadel_bunker_collapse",
            "objective_name": "4th Fleet Hilltop Command Bunker",
            "hud_label": "Hilltop bunker",
            "origin": f"-3600 15000 {fmt(z_t4)}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s2_reqs,
            "model_built": "models/dublonisland/props/citadel_bulkhead.glb",
            "model_destroyed": "models/dublonisland/props/citadel_bulkhead_destroyed.glb",
            "solid_boxes": "-80 -80 0 80 80 120",
            "on_destroyed_target": "ev6_citadel_relay",
            "announce_destroyed": "Allies collapsed the 4th Fleet Command Bunker — the Radio Mast is falling!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "hospital_munitions_dump",
            "objective_name": "Naval Hospital Munitions & Rail Depot",
            "hud_label": "Rail depot",
            "origin": f"13200 16800 {fmt(ground_z(13200, 16800, z_hosp))}",
            "angle": fmt(RAIL_YAW),
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s2_reqs,
            "model_built": "models/dublonisland/props/hospital_rail_depot.glb",
            "model_destroyed": "models/dublonisland/props/hospital_rail_depot_wreck.glb",
            "solid_boxes": "-96 -64 0 96 64 96",
            "on_destroyed_target": "ev7_rail_relay",
            "announce_destroyed": "Allies detonated the Naval Hospital Munitions Rail Depot!",
        },
        # Constructible Command Posts (All stages — grounded to exact terrain Z!)
        {
            "classname": "egw_objective",
            "objective_id": "cp_oil_depot",
            "objective_name": "Oil Depot Command Post",
            "hud_label": "Oil depot CP",
            "origin": f"-6800 -9200 {fmt(ground_z(-6800, -9200, z_oil))}",
            "angle": "45",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "command_post",
            "radius": "160",
            "model_built": "models/dublonisland/props/command_post.glb",
            "model_unbuilt": "models/dublonisland/props/command_post_unbuilt.glb",
            "solid_boxes": "-64 -48 0 64 48 80",
        },
        {
            "classname": "egw_objective",
            "objective_id": "cp_roro",
            "objective_name": "Roro Village Command Post",
            "hud_label": "Roro CP",
            "origin": f"-11800 5800 {fmt(ground_z(-11800, 5800, z_roro))}",
            "angle": "90",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "command_post",
            "radius": "160",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublonisland/props/command_post.glb",
            "model_unbuilt": "models/dublonisland/props/command_post_unbuilt.glb",
            "solid_boxes": "-64 -48 0 64 48 80",
        },
        {
            "classname": "egw_objective",
            "objective_id": "cp_navy_hq",
            "objective_name": "Kuchua North Command Post",
            "hud_label": "Kuchua CP",
            "origin": f"-1200 13200 {fmt(ground_z(-1200, 13200, z_hq))}",
            "angle": "180",
            "kind": "constructible",
            "team": "axis",
            "rebuildable": "1",
            "effect": "command_post",
            "radius": "160",
            "requires_objectives": s2_reqs,
            "model_built": "models/dublonisland/props/command_post.glb",
            "model_unbuilt": "models/dublonisland/props/command_post_unbuilt.glb",
            "solid_boxes": "-64 -48 0 64 48 80",
        },
    ]
    for obj in objectives:
        entities.append(entity_block(obj))

    # The span starts broken. Each completed build or demolition toggles the sloped
    # collision with the wreck model. The objective itself owns the level boxes.
    entities.append(entity_block(
        {"classname": "func_static", "targetname": "kuchua_wreck", "origin": "-1600 5800 80"},
        brushes=kuchua_wreck_brushes(),
        comment="Kuchua Causeway: collision for both broken halves",
    ))

    # Stage 3 Win Objective 3/3: 2x Combined Fleet Cipher Books (on 4th Fleet HQ 2nd-floor chart table) + Signal Pier Dropoff
    for idx, ox in ((1, -2040), (2, -1960)):
        entities.append(
            entity_block(
                {
                    "classname": "egw_carryable",
                    "objective_id": f"cipher_book_{idx}",
                    "carryable_id": "cipher_books",
                    "objective_name": f"Combined Fleet Cipher Book #{idx}",
                    "hud_label": f"Book #{idx}",
                    "team": "allies",
                    "model": "models/dublonisland/props/ijn_cipher_books.glb",
                    "origin": f"{ox} 13160 {fmt(z_hq_actual + 176)}",  # on the chart table (local y -60..-20)
                    "radius": "56",
                    "return_secs": "30",
                    "defender_return": "1",
                    "respawn_on_capture": "0",
                    "requires_objectives": s2_reqs,
                },
                comment=f"Stage 3 Carryable Cipher Book #{idx} (4th Fleet HQ 2nd Floor Chart Table)",
            )
        )
    entities.append(
        entity_block(
            {
                "classname": "egw_dropoff_zone",
                "objective_id": "cipher_extraction",
                "objective_name": "Mwanon Bay Signal Pier Extraction",
                "hud_label": "Signal pier",
                "carryable_id": "cipher_books",
                "team": "allies",
                "count_target": "2",
                "origin": "1400 9800 96",
                "radius": "160",
                "requires_objectives": s2_reqs,
                "announce_complete": "Allies have extracted both Combined Fleet Cipher Books!",
            },
            comment="Stage 3 Carryable Dropoff Zone (Signal Pier)",
        )
    )

    # 3 Recapturable Forward Capture Flags (with Permanent Stage Lock & Authored Flagpoles — grounded to exact terrain Z!)
    flags = [
        {
            "classname": "egw_capture_flag",
            "flag_id": "flag_dublon_town",
            "flag_name": "Dublon Town Square",
            "hud_label": "Town square",
            "initial_team": "axis",
            "lock_team": "allies",
            "lock_on_objectives": s1_reqs,
            "model_axis": "models/dublonisland/props/flagpole_axis.glb",
            "model_allies": "models/dublonisland/props/flagpole_allies.glb",
            "model_neutral": "models/dublonisland/props/flagpole_neutral.glb",
            "origin": f"1400 -4800 {fmt(ground_z(1400, -4800, z_town))}",
            "radius": "112",
        },
        {
            "classname": "egw_capture_flag",
            "flag_id": "flag_comms_ridge",
            "flag_name": "Comms Ridge Courtyard",
            "hud_label": "Comms ridge",
            "initial_team": "axis",
            "lock_team": "allies",
            "requires_objectives": s1_reqs,
            "lock_on_objectives": s2_reqs,
            "model_axis": "models/dublonisland/props/flagpole_axis.glb",
            "model_allies": "models/dublonisland/props/flagpole_allies.glb",
            "model_neutral": "models/dublonisland/props/flagpole_neutral.glb",
            "origin": f"-1000 800 {fmt(ground_z(-1000, 800, 256))}",
            "radius": "112",
        },
        {
            "classname": "egw_capture_flag",
            "flag_id": "flag_hospital",
            "flag_name": "Naval Hospital Courtyard",
            "hud_label": "Hospital yard",
            "initial_team": "axis",
            "requires_objectives": s2_reqs,
            "model_axis": "models/dublonisland/props/flagpole_axis.glb",
            "model_allies": "models/dublonisland/props/flagpole_allies.glb",
            "model_neutral": "models/dublonisland/props/flagpole_neutral.glb",
            "origin": f"10400 15200 {fmt(ground_z(10400, 15200, z_hosp))}",
            "radius": "112",
        },
    ]
    for fl in flags:
        # Static GLB hulls keep the plinth and mast solid while the cloth travels.
        x, y, z = map(float, fl["origin"].split())
        add_prop("models/dublonisland/props/flag_mast.glb", x, y, z)
        fl["hoist_drop"] = "76"
        entities.append(entity_block(fl, comment=f"Forward Capture Flag: {fl['flag_id']}"))

    # ------------------------------------------------------------------
    # 7. SEVEN DYNAMIC WORLD-CHANGING BATTLEFIELD EVENTS (TRIGGER GRAPH)
    # ------------------------------------------------------------------
    # Event #1: Oil Tank Farm Inferno & Hull Rupture
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev1_oil_relay", "target": "ev1_oil_delay", "origin": f"-6000 -9600 {fmt(z_oil + 64)}"}, comment="Event #1: Oil Tank Inferno"))
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev1_oil_delay", "wait": "2.5", "target": "ev1_oil_blast", "origin": f"-6000 -9600 {fmt(z_oil + 96)}"}))
    entities.append(
        entity_block(
            {"classname": "func_explosive", "targetname": "ev1_oil_blast", "health": "9999", "dmg": "350", "radius": "512", "target": "ev1_oil_fire"},
            brushes=[box_brush(-6060, -9640, z_oil, -5940, -9560, z_oil + 64, TEX_METAL_DARK)],
        )
    )
    entities.append(
        entity_block(
            {"classname": "trigger_hurt", "targetname": "ev1_oil_fire", "effect": "fire",
             "dmg": "25", "spawnflags": "17"},  # Start Off (1) + Slow (16)
            brushes=[box_brush(-6400, -10000, z_oil, -5600, -9200, z_oil + 160, TEX_TRIGGER)],
        )
    )

    # Event #2: Harbor Anti-Boat Boom Detonation (spans Mwanon Bay's deep East Sea entrance Y=1800..5000 at X=11200; sinks below Z=-160)
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev2_boom_relay", "target": "ev2_boom_chains", "origin": "5200 -5400 128"}, comment="Event #2: Harbor Anti-Boat Boom"))
    entities.append(
        entity_block(
            {"classname": "func_door", "targetname": "ev2_boom_chains", "angle": "-2", "speed": "64", "wait": "-1", "lip": "-160"},
            brushes=harbor_boom_brushes(*boom),
        )
    )

    entities.append(
        entity_block(
            {"classname": "func_door", "targetname": "ev2_boom_chains", "angle": "-2",
             "speed": "64", "wait": "-1", "lip": "-160"},
            brushes=harbor_boom_brushes(-7000, 5344, 5808, along_x=True),
            comment="Harbor landing boom across the crane berth",
        )
    )

    # Event #3: Nenengua AA Magazine Cook-Off & Cliff Landslide
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev3_aa_relay", "target": "ev3_cookoff_1", "origin": f"15900 -1000 {fmt(z_aa + 64)}"}, comment="Event #3: Nenengua AA Cook-Off & Landslide"))
    # The ready-ammunition stack sits in the gunless fourth revetment, not inside a gun mount.
    mag_x, mag_y = next((gx, gy) for gx, gy, _, has_gun in aa_pits if not has_gun)
    mag_z = footprint_min_z(mag_x, mag_y, 150, 150, z_aa)
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev3_cookoff_1", "wait": "0.8", "target": "ev3_pit_blast", "origin": f"{fmt(mag_x)} {fmt(mag_y)} {fmt(mag_z + 64)}"}))
    entities.append(
        entity_block(
            {"classname": "func_explosive", "targetname": "ev3_pit_blast", "health": "9999", "dmg": "250", "radius": "384", "target": "ev3_landslide"},
            brushes=[
                # Shell crates (48 x 24 x 20) stacked three across, two on top and one askew,
                # with gaps so they read as separate boxes rather than one block.
                box_brush(mag_x - 78, mag_y - 12, mag_z - 12, mag_x - 30, mag_y + 12, mag_z + 20, TEX_WOOD, top_tex=TEX_PLANK),
                box_brush(mag_x - 24, mag_y - 12, mag_z - 12, mag_x + 24, mag_y + 12, mag_z + 20, TEX_WOOD, top_tex=TEX_PLANK),
                box_brush(mag_x + 30, mag_y - 12, mag_z - 12, mag_x + 78, mag_y + 12, mag_z + 20, TEX_WOOD, top_tex=TEX_PLANK),
                box_brush(mag_x - 52, mag_y - 10, mag_z + 20, mag_x - 4, mag_y + 14, mag_z + 40, TEX_WOOD, top_tex=TEX_PLANK),
                box_brush(mag_x + 2, mag_y - 14, mag_z + 20, mag_x + 50, mag_y + 10, mag_z + 40, TEX_WOOD, top_tex=TEX_PLANK),
                box_brush(mag_x - 12, mag_y + 30, mag_z - 12, mag_x + 12, mag_y + 78, mag_z + 20, TEX_WOOD, top_tex=TEX_PLANK),
            ],
        )
    )
    entities.append(
        entity_block(
            {"classname": "func_static", "targetname": "ev3_landslide", "spawnflags": "1"},  # Start Invisible -> blocks Axis upper road
            brushes=nenengua_landslide_brushes(ground_z),
        )
    )

    # Event #4: raise the water 64 units, from 4 below the hall floor to 12 below
    # the dry galleries. The bottom stays buried and only the top face is drawn.
    rise, speed, lip = 64, 18, 8
    water_top = z_hall - 4
    entities.append(entity_block({
        "classname": "target_relay", "targetname": "ev4_flood_relay",
        "target": "ev4_flood_delay", "origin": f"-4800 1900 {fmt(z_hall + 96)}",
    }, comment="Event #4: Flood the communications tunnel generator hall"))
    entities.append(entity_block({
        "classname": "target_delay", "targetname": "ev4_flood_delay", "wait": "4.0",
        "target": "ev4_flood_water", "origin": f"-4800 1900 {fmt(z_hall + 112)}",
    }))
    entities.append(entity_block(
        {"classname": "func_door", "targetname": "ev4_flood_water",
         "origin": f"-4800 1700 {fmt(z_hall)}", "angle": "-1", "speed": fmt(speed),
         "wait": "-1", "lip": fmt(lip)},
        brushes=[box_brush(-4928, 1056, water_top - rise - lip, -4672, 2344, water_top,
                           "textures/common/caulk", top_tex=TEX_WATER)],
    ))
    def cave_in(delay, prefix, warning, floor, clearance, sections):
        # Drop independently from just behind the ceiling. Each mover spans
        # its travel (lip 0), so even sloping debris finishes flush with the
        # floor. Only moving crushers deal damage. No lingering hurt volume.
        travel = clearance + 4
        bottom = floor + travel
        west = min(section[0] for section in sections)
        east = max(section[2] for section in sections)
        south_edge = min(section[1] for section in sections)
        north_edge = max(section[3] for section in sections)
        # Dust vents at the exposed edges, outside the settled brush.
        for i, (x0, y0, x1, y1, vent_x, vent_y) in enumerate(sections):
            target = f"{prefix}_{i}"
            vent = f"{vent_x} {vent_y} {fmt(floor + 12)}"
            entities.append(entity_block({
                "classname": "target_delay", "targetname": delay, "target": target,
                "wait": fmt(warning + i * 0.18),
                "origin": f"{fmt((x0 + x1) / 2)} {fmt((y0 + y1) / 2)} {fmt(floor + 96)}",
            }))
            entities.append(entity_block({
                "classname": "target_speaker", "targetname": target, "origin": vent,
                "noise": f"sound/world/debris{i + 1}.wav",
            }))
            # Break up the exposed faces with pitched slabs and shorter
            # fragments. Alternate the high end of the broken roof.
            top = bottom + travel
            low = top - 22
            south, north = (top, low) if i % 2 else (low, top)
            brushes = [
                box_brush(x0, y0, bottom, x1, y1, top, TEX_RUBBLE,
                          top_plane=(south, north, south)),
            ]
            if y0 == south_edge:
                brushes.append(box_brush(x0 + 14, y0 - 16, bottom, x1 - 32, y0, bottom + 76,
                                         TEX_STONE, top_plane=(bottom + 30, bottom + 52, bottom + 54)))
            if y1 == north_edge:
                brushes.append(box_brush(x0 + 36, y1, bottom, x1 - 18, y1 + 16, bottom + 88,
                                         TEX_RUBBLE, top_plane=(bottom + 88, bottom + 56, bottom + 42)))
            if x0 == west:
                brushes.append(box_brush(x0 - 14, y0 + 32, bottom, x0, y1 - 20, bottom + 70,
                                         TEX_RUBBLE, top_plane=(bottom + 54, bottom + 22, bottom + 70)))
            if x1 == east:
                brushes.append(box_brush(x1, y0 + 16, bottom, x1 + 18, y1 - 36, bottom + 90,
                                         TEX_STONE, top_plane=(bottom + 48, bottom + 90, bottom + 28)))
            entities.append(entity_block({
                "classname": "func_door", "targetname": target, "angle": "-2",
                "spawnflags": "20", "lip": "0", "wait": "-1", "dmg": "999",
                "speed": fmt(travel / (0.62, 0.55, 0.68)[i]), "impact_dust": vent,
            }, brushes=brushes))

    # Event #5: Roro war room, starting at the demolished columns.
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev5_roro_relay", "target": "ev5_roro_delay", "origin": f"-13400 5600 {fmt(z_roro + 96)}"}, comment="Event #5: Roro Underground HQ Cave-In"))
    cave_in("ev5_roro_delay", "ev5_roro_crush", 5, z_roro, 128, [
        (-13494, 5380, -13316, 5820, -13400, 5350),
        (-13680, 5392, -13494, 5812, -13712, 5600),
        (-13316, 5386, -13120, 5808, -13084, 5600),
    ])

    # Event #6: the Citadel passage caves in as the radio mast starts falling.
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev6_citadel_relay", "target": "ev6_citadel_exec", "origin": f"-3600 15000 {fmt(z_t4 + 96)}"}, comment="Event #6: Citadel Cave-In & Falling Radio Mast"))
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev6_citadel_exec", "wait": "3.0", "target": "ev6_mast_fall", "origin": f"-3600 15000 {fmt(z_t4 + 112)}"}))
    cave_in("ev6_citadel_exec", "ev6_citadel_crush", 3, z_t4, 164, [
        (-3694, 14944, -3506, 15064, -3600, 14920),
        (-3694, 15064, -3506, 15184, -3600, 15216),
        (-3694, 14816, -3506, 14944, -3600, 14784),
    ])
    # Roll about X takes the upright mast due south. Aim between the north
    # balcony posts, just over the 34 u rail. The buried pivot keeps the
    # start of the fallen walkway within a single step of the approach road.
    mx, my, half = -2150, 14200, 20
    hinge = ground_z(mx, my, 384) - 8
    run, rise = my - (13200 + 220), z_hq_actual + 144 + 34 - hinge
    length = math.sqrt(run**2 + rise**2 - half**2)
    roll = math.degrees(math.atan2(run, rise) + math.atan2(half, length))
    entities.append(
        entity_block(
            {"classname": "func_door_rotating", "targetname": "ev6_mast_fall",
             "distance": fmt(roll), "speed": fmt(roll / 2), "wait": "-1",
             "dmg": "500", "spawnflags": "68"},  # X-axis, crusher, 2 s after the 3 s delay
            brushes=[
                box_brush(mx - 8, my - 8, hinge - 8, mx + 8, my + 8, hinge + 8, TEX_ORIGIN),
                box_brush(mx - 48, my - half, hinge, mx + 48, my + half, hinge + length, TEX_METAL),
            ],
            comment="4th Fleet Radio Mast: topples south onto the HQ balcony",
        )
    )

    # Event #7: Naval Hospital Narrow-Gauge Ordnance Rail Chain -> blows rear wall off NE Pillbox
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev7_rail_relay", "target": "ev7_cart_1", "origin": f"13200 16800 {fmt(ground_z(13200, 16800, z_hosp) + 64)}"}, comment="Event #7: Hospital Munitions Rail Chain"))
    for step, cx in enumerate(RAIL_CARTS, start=1):
        cy = 16800 + (cx - 13200) // 2
        nxt = f"ev7_cart_{step + 1}" if step < len(RAIL_CARTS) else "ev7_pillbox_rear"
        cz = ground_z(cx, cy)
        entities.append(entity_block({"classname": "target_delay", "targetname": f"ev7_cart_{step}", "wait": "0.5", "target": f"ev7_boom_{step}", "origin": f"{cx} {cy} {fmt(cz + 64)}"}))
        entities.append(
            entity_block(
                {"classname": "func_explosive", "targetname": f"ev7_boom_{step}", "health": "9999", "dmg": "220", "radius": "256", "target": nxt},
                brushes=carts[cx],
            )
        )
    # Rear wall of NE Shoreline Pillbox blown open by the rail chain!
    entities.append(
        entity_block(
            {"classname": "func_explosive", "targetname": "ev7_pillbox_rear", "health": "9999", "dmg": "280", "radius": "320"},
            brushes=[box_brush(15128, 17728, z_pb + 16, 15254, 17746, z_pb + 88, TEX_CONCRETE)],
        )
    )

    # ------------------------------------------------------------------
    # 8. 128-PLAYER SPAWN NETWORK (HQ + FORWARD FLAGS + STAGE LOCK-INS)
    # ------------------------------------------------------------------
    # Allies Stage 1 Rear HQ (3-exit bomb-proof Aircraft Storage Cavern + Seaplane Apron)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -9200, -13420, z_cav, 270, count=12, spacing=80, cols=4, extra={"stage": "1"}, comment="Allies HQ Spawns (3-Exit Aircraft Cavern)")
    add_spawn_cluster(entities, "team_CTF_bluespawn", -10200, -16200, None, 90, count=12, spacing=96, cols=4, extra={"stage": "1"}, ground_fn=ground_z)
    # Stage 1 Contested Forward Flag Spawns (Dublon Town Square)
    add_spawn_cluster(entities, "info_player_deathmatch", 1400, -4600, None, 90, count=12, spacing=88, cols=4, extra={"flag_id": "flag_dublon_town", "stage": "1"}, comment="Dublon Town Flag Forward Spawns", ground_fn=ground_z)
    # Stage 2 Allies Permanent Forward Spawns (Oil Depot Plateau)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -5050, -9660, None, 90, count=16, spacing=88, cols=4, extra={"requires_objectives": s1_reqs, "stage": "2"}, comment="Allies Stage 2 Permanent Forward Spawns", ground_fn=ground_z)
    # Stage 2 Contested Forward Flag Spawns (Comms Ridge Courtyard)
    add_spawn_cluster(entities, "info_player_deathmatch", -1000, 560, None, 90, count=12, spacing=88, cols=4, extra={"flag_id": "flag_comms_ridge", "requires_objectives": s1_reqs, "stage": "2"}, comment="Comms Ridge Flag Forward Spawns", ground_fn=ground_z)
    # Stage 3 Allies Permanent Forward Spawns (4th Fleet Bridgehead & Roro West Bypass)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -1600, 10944, None, 90, count=12, spacing=88, cols=4, extra={"requires_objectives": s2_reqs, "stage": "3"}, comment="Allies Stage 3 North Bridgehead Spawns", ground_fn=ground_z)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -11800, 6096, None, 45, count=8, spacing=88, cols=4, extra={"requires_objectives": s2_reqs, "stage": "3"}, ground_fn=ground_z)
    # Stage 3 Contested Forward Flag Spawns (Naval Hospital Courtyard)
    add_spawn_cluster(entities, "info_player_deathmatch", 10016, 15136, None, 180, count=12, spacing=88, cols=4, extra={"flag_id": "flag_hospital", "requires_objectives": s2_reqs, "stage": "3"}, comment="Naval Hospital Flag Forward Spawns", ground_fn=ground_z)

    # Axis Defense Spawns (Stage 1 Forward + Axis HQ Citadel & Hospital Bastion)
    add_spawn_cluster(entities, "team_CTF_redspawn", -4400, 17400, None, 270, count=24, spacing=96, cols=6, extra={"stage": "1"}, comment="Axis HQ Command Citadel Spawns", ground_fn=ground_z)
    # Centre both rows in the east-west aisle between the pits. The old centre column
    # spawned under the net at (15350, -1150), facing straight into a corner post.
    add_spawn_cluster(entities, "team_CTF_redspawn", 15048, -1150, None, 225, count=8, spacing=96, cols=4, extra={"stage": "1"}, comment="Axis Nenengua AA Garrison Spawns", ground_fn=ground_z)
    add_spawn_cluster(entities, "team_CTF_redspawn", 10800, 16120, None, 225, count=8, spacing=96, cols=4, extra={"stage": "1"}, comment="Axis Naval Hospital Garrison Spawns", ground_fn=ground_z)

    # Intermission Scenic Camera (overlooking Mwanon Bay, Causeway & Island-in-the-Sea)
    entities.append(
        entity_block(
            {
                "classname": "info_player_intermission",
                "origin": "4200 2200 1800",
                "angles": "22 155 0",
            },
            comment="Intermission camera overlooking Mwanon Bay & Kuchua Causeway",
        )
    )

    # ------------------------------------------------------------------
    # 9. VEHICLES, AMPHIBIOUS CRAFT & ALL 3 WATERCRAFT BOAT CLASSES
    # ------------------------------------------------------------------
    vehicle_pads: list[dict[str, object]] = [
        # Allies HQ Seaplane Base (Stage 1: 2 Dinghies, 2 Troop Launches, 1 Gunboat, 2 Amtracs, 3 Light Cars, 2 Tanks, 2 Trucks)
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "-9000 -19200 0", "angle": "270"},
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "-8200 -19200 0", "angle": "270"},
        {"vehicle_type": "troop_launch", "team": "allies", "origin": "-5100 -18400 0", "angle": "0"},
        {"vehicle_type": "troop_launch", "team": "allies", "origin": "-5100 -17800 0", "angle": "0"},
        {"vehicle_type": "gunboat_carrier", "team": "allies", "origin": "-4100 -18400 0", "angle": "0"},
        {"vehicle_type": "amtrac_lvt", "team": "allies", "origin": "-10000 -17000 64", "angle": "270"},
        {"vehicle_type": "amtrac_lvt", "team": "allies", "origin": "-7200 -17000 64", "angle": "270"},
        {"vehicle_type": "light_car", "team": "allies", "origin": "-8400 -16000 64", "angle": "90"},
        {"vehicle_type": "light_car", "team": "allies", "origin": "-8100 -16000 64", "angle": "90"},
        {"vehicle_type": "light_car", "team": "allies", "origin": "-7800 -16000 64", "angle": "90"},
        {"vehicle_role": "tank", "team": "allies", "origin": "-10800 -15800 64", "angle": "90"},
        {"vehicle_role": "tank", "team": "allies", "origin": "-10400 -15800 64", "angle": "90"},
        {"vehicle_role": "transport_truck", "team": "allies", "origin": "-6400 -15800 64", "angle": "90"},
        {"vehicle_role": "transport_truck", "team": "allies", "origin": "-6000 -15800 64", "angle": "90"},
        # Stage 2 Unlocked Allied Forward Pads (Main Fuel Dock + Dublon Town + Roro West Cove)
        {"vehicle_type": "troop_launch", "team": "allies", "origin": "-3100 -11400 0", "angle": "90", "requires_objectives": s1_reqs},
        {"vehicle_type": "troop_launch", "team": "allies", "origin": "-3100 -10800 0", "angle": "90", "requires_objectives": s1_reqs},
        {"vehicle_type": "gunboat_carrier", "team": "allies", "origin": "-4100 -11400 0", "angle": "90", "requires_objectives": "seawall_breach"},
        {"vehicle_type": "amtrac_lvt", "team": "allies", "origin": f"-4400 -10200 {fmt(ground_z(-4400, -10200, 64) + 16)}", "angle": "90", "requires_objectives": s1_reqs},
        # East of the silo berm and fire, facing the clear lane beyond the infantry spawns.
        {"vehicle_role": "tank", "team": "allies", "origin": f"-5020 -9240 {fmt(ground_z(-5020, -9240, z_oil) + 16)}", "angle": "90", "requires_objectives": s1_reqs},
        # Afloat off the town beach (the +96 town pad and airstrip reach Y=-6300; the waterline is Y~=-7050)
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "2400 -7500 0", "angle": "270", "requires_objectives": s1_reqs},
        # The second town dinghy waits beside the pier ladder, facing out through the open boom.
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "5440 -6808 0", "angle": "270", "requires_objectives": s1_reqs},
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "-18600 3880 0", "angle": "90", "requires_objectives": s1_reqs},
        {"vehicle_type": "light_car", "team": "allies", "origin": f"1800 -4800 {fmt(ground_z(1800, -4800, z_town) + 16)}", "angle": "90", "requires_objectives": s1_reqs},
        # Stage 3 Unlocked Allied North Bridgehead Recon Car
        {"vehicle_type": "light_car", "team": "allies", "origin": f"-1200 10600 {fmt(ground_z(-1200, 10600, 128) + 16)}", "angle": "90", "requires_objectives": s2_reqs},
        # Hospital Pier Boats (dynamic ownership follows flag_hospital!)
        {"vehicle_type": "troop_launch", "team": "owner", "flag_id": "flag_hospital", "origin": "8200 12000 0", "angle": "225", "requires_objectives": s2_reqs},
        {"vehicle_type": "gunboat_carrier", "team": "owner", "flag_id": "flag_hospital", "origin": "9000 12000 0", "angle": "225", "requires_objectives": s2_reqs},
        # Axis HQ North Pier & Citadel Motor Pool
        {"vehicle_type": "motor_dinghy", "team": "axis", "origin": "-5000 11900 0", "angle": "270"},
        {"vehicle_type": "motor_dinghy", "team": "axis", "origin": "-4200 11900 0", "angle": "270"},
        {"vehicle_type": "troop_launch", "team": "axis", "origin": "-5200 12500 0", "angle": "270"},
        {"vehicle_type": "troop_launch", "team": "axis", "origin": "-4000 12500 0", "angle": "270"},
        {"vehicle_type": "gunboat_carrier", "team": "axis", "origin": "-4600 11400 0", "angle": "270"},
        {"vehicle_type": "light_car", "team": "axis", "origin": f"-4000 16800 {fmt(ground_z(-4000, 16800, 720) + 16)}", "angle": "270"},
        {"vehicle_type": "light_car", "team": "axis", "origin": f"-3700 16800 {fmt(ground_z(-3700, 16800, 720) + 16)}", "angle": "270"},
        {"vehicle_type": "light_car", "team": "axis", "origin": f"-3400 16800 {fmt(ground_z(-3400, 16800, 720) + 16)}", "angle": "270"},
        {"vehicle_role": "tank", "team": "axis", "origin": f"-5000 16800 {fmt(ground_z(-5000, 16800, 720) + 16)}", "angle": "270"},
        {"vehicle_role": "tank", "team": "axis", "origin": f"-5400 16800 {fmt(ground_z(-5400, 16800, 720) + 16)}", "angle": "270"},
        {"vehicle_role": "transport_truck", "team": "axis", "origin": f"-4600 16200 {fmt(ground_z(-4600, 16200, 720) + 16)}", "angle": "270"},
        {"vehicle_role": "transport_truck", "team": "axis", "origin": f"-4200 16200 {fmt(ground_z(-4200, 16200, 720) + 16)}", "angle": "270"},
    ]
    for vp in vehicle_pads:
        props = {"classname": "vehicle_spawn", "respawn_time": "22"}
        props.update(vp)
        entities.append(entity_block(props))

    # ------------------------------------------------------------------
    # 10. FIXED MG42 EMPLACEMENTS (38) & CABINET PAIRS (20 PAIRS)
    # ------------------------------------------------------------------
    # Tuple: (x, y, explicit_floor_z_or_None_for_terrain, yaw)
    mg_sites: list[tuple[float, float, float | None, float]] = [
        # Seaplane perimeter & Oil Depot approaches (open apron flanks)
        (-11000, -16800, None, 90), (-6200, -16800, None, 90),
        # South of the fire's Y=-10000 edge, clear of the tank berms, then
        # west of the north tank's outer wall (X=-6312).
        (-6360, -10180, None, 240), (-5640, -10180, None, 270),
        (-6460, -9020, None, 180), (-3600, -10400, 64.0, 225),
        # Dublon Town & Harbor Seawall (clear of shop-house walls & church steps!)
        (360, -5340, None, 270), (1400, -5340, None, 270),
        (2560, -5340, None, 270), (3360, -5340, None, 225),
        (5000, -5360, None, 225), (5400, -5360, None, 315),
        # Civil Hospital, Truk Shrine & Nenengua AA Battery (clear of entry steps & torii!)
        (6410, -1920, None, 270), (8880, -2640, None, 180),
        (14900, -1600, None, 225), (15600, -1700, None, 270),
        (16100, -1200, None, 0), (15300, -600, None, 135),
        # Comms Ridge, 100m Tunnel Approaches (flanking mouths, NOT blocking!) & Kuchua Causeway Passing Bays
        (-1280, 620, None, 270), (-720, 620, None, 270),
        (-3220, 820, None, 0), (-6380, 2280, None, 180),
        (-1736, 2600, 80.0, 270), (-1464, 4800, 80.0, 270),
        (-1736, 6800, 80.0, 270), (-1464, 9000, 80.0, 270),
        # Roro HQ & West Submarine Cove
        (-11600, 5400, None, 270), (-12400, 5400, None, 0),
        (-17600, 4200, 64.0, 180),
        # 4th Fleet Gatehouse shelves, HQ 2nd-floor SOUTH front balcony, Citadel & Naval Hospital
        *shelf_guns,
        (-2280, 12996, z_hq_actual + 144.0, 270), (-1720, 12996, z_hq_actual + 144.0, 270),
        (-4200, 17000, None, 270), (-4800, 17000, None, 270),
        (9800, 14380, None, 270), (11000, 14380, None, 270),
        (15190, 17810, z_pb + 16.0, 225),
    ]
    for site in mg_sites:
        mx, my, floor_z, ma = site
        shelf = site in shelf_guns
        fz = floor_z if floor_z is not None else ground_z(mx, my, 64.0)
        # Center shelf fire in the 48..66 u slit. The server raises the gun
        # 24 u above the map origin, including when the tripod is omitted.
        origin_z = fz + (57 if shelf else 48) - 24
        entities.append(
            entity_block(
                {
                    "classname": "misc_mg42",
                    "origin": f"{fmt(mx)} {fmt(my)} {fmt(origin_z)}",
                    "angle": fmt(ma),
                    "harc": "45" if shelf else "60",
                    "varc": "16" if shelf else "45",
                    **({"spawnflags": "2"} if shelf else {}),  # shelf replaces tripod
                }
            )
        )

    # 20 Health + Ammo Cabinet Pairs (40 entities — strictly ON floors/courtyards, clear of raised slabs, facing AWAY from walls!)
    # Tuple: (cx, cy, explicit_floor_z_or_None_for_terrain, facing_yaw)
    # Stand front faces +X at angle=0; pair sits side-by-side perpendicular to facing direction.
    cabinet_pairs: list[tuple[float, float, float | None, float]] = [
        (-9400, -13020, z_cav, 270), (-9000, -13020, z_cav, 270),  # Allies Cavern HQ north wall -> face South (270)
        (-11280, -16200, None, 0),       # East of Seaplane HQ exterior -> face East (0, away from HQ wall)
        (-6500, -9340, None, 270),       # Both cabinets west of the oil fire (X=-6400)
        (-3704, -10320, 64.0, 0),        # Main Fuel Dock west edge, facing east clear of the central MG
        (1200, -4700, None, 270),        # Dublon Town Square -> face South
        (2640, -4780, None, 180),        # West exterior of Catholic Church -> face West (180, away from church wall)
        (6200, -1340, None, 90),         # North exterior of Civil Hospital -> face North (90, away from hospital wall)
        (9200, -2580, None, 90),         # North exterior of Shinto Shrine -> face North (90, away from shrine)
        (15600, -1200, None, 180),       # Nenengua AA courtyard -> face West
        (-1000, 960, None, 270),         # South exterior of Comms Ridge HQ -> face South (270, away from HQ wall)
        (-4906, 1700, z_hall, 0),          # 100m Tunnel Generator Hall west wall -> face East (0)
        (-1940, 10474, None, 90),        # Covered supply bay west of the north gatehouse lane
        (-11800, 5600, None, 270),       # Roro Village courtyard -> face South
        (-17700, 4200, 64.0, 180),       # West Submarine Cove Pier deck (ON pier at Y=4200, z=64!) -> face West
        (-2000, 12880, None, 270),       # South exterior courtyard of 4th Fleet HQ -> face South (270, away from HQ!)
        (-4400, 17200, None, 270),       # Axis Citadel south courtyard -> face South
        (-4000, 17200, None, 270),       # Axis Citadel east courtyard -> face South
        (10512, 15200, None, 270),       # Naval Hospital central courtyard -> face South
        (13000, 16600, None, 180),       # Hospital Munitions Depot -> face West
    ]
    for cx, cy, floor_z, yaw in cabinet_pairs:
        # Place health & ammo side-by-side perpendicular to facing direction (28 u apart from center)
        rad = math.radians(yaw)
        tx, ty = -math.sin(rad) * 28.0, math.cos(rad) * 28.0
        hx, hy = cx - tx, cy - ty
        ax, ay = cx + tx, cy + ty
        cz_h = floor_z if floor_z is not None else ground_z(hx, hy, 64.0)
        cz_a = floor_z if floor_z is not None else ground_z(ax, ay, 64.0)
        entities.append(entity_block({"classname": "misc_cabinet_health", "origin": f"{fmt(hx)} {fmt(hy)} {fmt(cz_h)}", "angle": fmt(yaw)}))
        entities.append(entity_block({"classname": "misc_cabinet_supply", "origin": f"{fmt(ax)} {fmt(ay)} {fmt(cz_a)}", "angle": fmt(yaw)}))

    # Tactical Location Callouts
    locations = [
        ("Nukan Seaplane Base", -8800, -16200, z_apron + 64),
        ("Aircraft Storage Cavern", -9200, -13920, z_cav + 64),
        ("10,000-Ton Oil Tank Farm", -6400, -9600, z_oil + 64),
        ("Main Fuel Dock", -3600, -11000, 128),
        ("Dublon Town Square", 1400, -4800, z_town + 64),
        ("Dublon Airstrip", 0.5 * (airstrip[0] + airstrip[2]), 0.5 * (airstrip[1] + airstrip[3]), z_town + 64),
        ("Dublon Harbor Seawall", 5200, -5400, 128),
        ("1928 Chuuk Civil Hospital", 6200, -1600, z_civil + 64),
        ("Truk Shinto Shrine", 9200, -2800, z_shrine + 64),
        ("Nenengua 12.7cm AA Battery", 15600, -1200, z_aa + 64),
        ("Comms Ridge Courtyard", -1000, 800, 320),
        ("Comms Tunnel Generator Hall", -4800, 1900, z_hall + 64),
        ("Kuchua Stone Causeway", -1600, 5800, 144),
        ("West Mangrove Footbridge", -6800, 5200, 96),
        ("East Reef Footbridge", 5200, 6400, 96),
        ("Roro IJA 52nd Div Underground HQ", -13400, 5600, z_roro + 64),
        ("West Submarine Cove", -17800, 4200, 128),
        ("4th Fleet Stone Gatehouse", -1600, 10400, 192),
        ("4th Fleet Naval HQ", -2000, 13200, z_hq + 192),
        ("Mwanon Bay Signal Pier", 1400, 9800, 128),
        ("4th Fleet Command Citadel", -4400, 17400, 784),
        ("4th Fleet Naval Hospital", 10400, 15200, z_hosp + 64),
        ("Hospital Munitions Rail Depot", 13200, 16800, z_hosp + 64),
    ]
    for msg, lx, ly, lz in locations:
        entities.append(entity_block({"classname": "target_location", "message": msg, "origin": f"{fmt(lx)} {fmt(ly)} {fmt(lz)}"}))

    # ------------------------------------------------------------------
    # 11. SET DRESSING: building surroundings, roadside works, shore life, tunnel fittings, ambience
    # (runs last so every placement is checked against the spawns, pads, MGs and props above)
    # ------------------------------------------------------------------
    set_dressing.emit(
        entities=entities, entity_block=entity_block, fmt=fmt, add_prop=add_prop, add_interior=add_interior,
        ground_z=ground_z,
        floors={"cav": z_cav, "t1": z_hall, "roro": z_roro, "roro_west": z_roro_west, "t4": z_t4},
    )

    return "\n".join(entities) + "\n"


def main() -> None:
    OUT_MAP.parent.mkdir(parents=True, exist_ok=True)
    text = build_map()
    OUT_MAP.write_text(text)
    print(f"Wrote {OUT_MAP} ({len(text):,} bytes, {text.count('\"classname\"')} entities)")


if __name__ == "__main__":
    main()
