#!/usr/bin/env python3
"""Generate the Phase 0 playable greybox TrenchBroom .map for Dublon Island.

All coordinates strictly follow maps/dublon_island/COORDINATES.md (360-degree
circumnavigable Pacific island inside [-20500, +20500] surrounded by open sea).
If maps/dublon_island/terrain/site_elevations.json exists, site ground heights
are automatically validated and snapped to the authored heightfield.
"""

from __future__ import annotations

import json
import math
from pathlib import Path
from typing import Iterable

ROOT = Path(__file__).resolve().parent.parent
OUT_MAP = ROOT / "maps" / "dublon_island.map"
ELEV_JSON = ROOT / "terrain" / "site_elevations.json"

# Stock pak0.pk3 shaders (referenced strictly by VFS path via allow_stock_paths)
TEX_CONCRETE = "textures/miltary_wall/concrete_m01"
TEX_CONCRETE_ALT = "textures/assault_rock/concrete_m02"
TEX_STONE = "textures/castle_wall/castle_c17"
TEX_TOWN = "textures/town_wall/town_c38a"
TEX_METAL = "textures/metal_misc/ametal_m01"
TEX_METAL_DARK = "textures/factory_sd/metal_wall1"
TEX_WOOD = "textures/wood/wood_m02"
TEX_PLANK = "textures/town_wood/wood_c08"
TEX_RUBBLE = "textures/rubble/debri_m01"
TEX_SANDBAG = "textures/props/bags_m01"
TEX_WATER = "textures/liquids_sd/siwa_water"
TEX_CAULK = "textures/common/caulk"
TEX_TRIGGER = "textures/common/trigger"
TEX_ORIGIN = "textures/common/origin"
TEX_CLIP = "textures/common/clip"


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
    bottom_tex: str = TEX_CAULK,
) -> str:
    """Return a valid Quake 3 axial box brush with outward-facing CW plane triples."""
    x0, x1 = min(x0, x1), max(x0, x1)
    y0, y1 = min(y0, y1), max(y0, y1)
    z0, z1 = min(z0, z1), max(z0, z1)
    tt = top_tex or tex
    bt = bottom_tex if tex not in (TEX_TRIGGER, TEX_ORIGIN, TEX_CLIP, TEX_WATER) else tex
    if tex in (TEX_TRIGGER, TEX_ORIGIN, TEX_CLIP, TEX_WATER):
        tt = tex
    fx0, fy0, fz0 = fmt(x0), fmt(y0), fmt(z0)
    fx1, fy1, fz1 = fmt(x1), fmt(y1), fmt(z1)
    planes = [
        f"( {fx0} {fy0} {fz0} ) ( {fx0} {fy1} {fz0} ) ( {fx0} {fy0} {fz1} ) {tex} 0 0 0 1 1",
        f"( {fx1} {fy0} {fz0} ) ( {fx1} {fy0} {fz1} ) ( {fx1} {fy1} {fz0} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fy0} {fz0} ) ( {fx0} {fy0} {fz1} ) ( {fx1} {fy0} {fz0} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fy1} {fz0} ) ( {fx1} {fy1} {fz0} ) ( {fx0} {fy1} {fz1} ) {tex} 0 0 0 1 1",
        f"( {fx0} {fy0} {fz0} ) ( {fx1} {fy0} {fz0} ) ( {fx0} {fy1} {fz0} ) {bt} 0 0 0 1 1",
        f"( {fx0} {fy0} {fz1} ) ( {fx0} {fy1} {fz1} ) ( {fx1} {fy0} {fz1} ) {tt} 0 0 0 1 1",
    ]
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
        f"( {fx0} {fys} {fzb} ) ( {fx1} {fys} {fzb} ) ( {fx0} {fyn} {fzb} ) {TEX_CAULK} 0 0 0 1 1",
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


def hollow_building_brushes(
    cx: float,
    cy: float,
    z: float,
    sx: float,
    sy: float,
    sh: float,
    wall_t: float = 16.0,
    door_w: float = 96.0,
    tex_wall: str = TEX_CONCRETE,
    tex_roof: str = TEX_METAL_DARK,
) -> list[str]:
    """Build a simple enterable greybox room with doors on +Y and -Y faces."""
    x0, x1 = cx - sx / 2, cx + sx / 2
    y0, y1 = cy - sy / 2, cy + sy / 2
    brushes = [
        # Floor slab + roof slab
        box_brush(x0, y0, z - 16, x1, y1, z, tex_wall),
        box_brush(x0 - 16, y0 - 16, z + sh, x1 + 16, y1 + 16, z + sh + 16, tex_roof),
        # West & East solid walls
        box_brush(x0, y0, z, x0 + wall_t, y1, z + sh, tex_wall),
        box_brush(x1 - wall_t, y0, z, x1, y1, z + sh, tex_wall),
    ]
    # South & North walls split around centered doorways (door_h = 112)
    door_h = min(112.0, sh - 16.0)
    dx0, dx1 = cx - door_w / 2, cx + door_w / 2
    for wy0, wy1 in ((y0, y0 + wall_t), (y1 - wall_t, y1)):
        brushes.append(box_brush(x0 + wall_t, wy0, z, dx0, wy1, z + sh, tex_wall))
        brushes.append(box_brush(dx1, wy0, z, x1 - wall_t, wy1, z + sh, tex_wall))
        brushes.append(box_brush(dx0, wy0, z + door_h, dx1, wy1, z + sh, tex_wall))
    return brushes


def stairs_brushes_x(
    x_start: float,
    x_end: float,
    y0: float,
    y1: float,
    z_start: float,
    z_end: float,
    steps: int,
    tex: str = TEX_CONCRETE,
) -> list[str]:
    """Walkable staircase rising from (x_start, z_start) to (x_end, z_end)."""
    out: list[str] = []
    dx = (x_end - x_start) / steps
    dz = (z_end - z_start) / steps
    for i in range(steps):
        sx0 = x_start + i * dx
        sx1 = x_start + (i + 1) * dx
        sz1 = z_start + (i + 1) * dz
        out.append(box_brush(sx0, y0, z_start - 16, sx1, y1, sz1, tex))
    return out


def pier_brushes(
    cx: float,
    cy: float,
    sx: float,
    sy: float,
    deck_z: float = 64.0,
    seabed_z: float = -224.0,
    tex_deck: str = TEX_CONCRETE,
    tex_pile: str = TEX_WOOD,
) -> list[str]:
    """Concrete pier deck supported by corner/intermediate pilings."""
    x0, x1 = cx - sx / 2, cx + sx / 2
    y0, y1 = cy - sy / 2, cy + sy / 2
    out = [box_brush(x0, y0, deck_z - 24, x1, y1, deck_z, tex_deck)]
    nx = max(2, int(sx // 512) + 1)
    ny = max(2, int(sy // 512) + 1)
    for ix in range(nx):
        px = x0 + 32 + ix * (sx - 64) / max(1, nx - 1)
        for iy in range(ny):
            py = y0 + 32 + iy * (sy - 64) / max(1, ny - 1)
            out.append(box_brush(px - 16, py - 16, seabed_z, px + 16, py + 16, deck_z - 24, tex_pile))
    return out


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
) -> list[str]:
    """Hollow subterranean concrete/rock tunnel tube with floor, ceiling, and side walls."""
    x0, x1 = min(x0, x1), max(x0, x1)
    y0, y1 = min(y0, y1), max(y0, y1)
    z0, z1 = floor_z, floor_z + clear_h
    out = [
        box_brush(x0, y0, z0 - wall_t, x1, y1, z0, tex),  # Floor
        box_brush(x0, y0, z1, x1, y1, z1 + wall_t, tex),  # Roof
    ]
    if open_ends == "x":
        out.append(box_brush(x0, y0 - wall_t, z0 - wall_t, x1, y0, z1 + wall_t, tex))
        out.append(box_brush(x0, y1, z0 - wall_t, x1, y1 + wall_t, z1 + wall_t, tex))
    else:
        out.append(box_brush(x0 - wall_t, y0, z0 - wall_t, x0, y1, z1 + wall_t, tex))
        out.append(box_brush(x1, y0, z0 - wall_t, x1 + wall_t, y1, z1 + wall_t, tex))
    return out


def load_site_elevations() -> dict[str, float]:
    if not ELEV_JSON.exists():
        return {}
    try:
        data = json.loads(ELEV_JSON.read_text())
        if isinstance(data, dict):
            out: dict[str, float] = {}
            for k, v in data.items():
                if isinstance(v, (int, float)):
                    out[k] = float(v)
                elif isinstance(v, dict) and "z" in v:
                    out[k] = float(v["z"])
            return out
    except Exception as exc:
        print(f"Warning: could not parse {ELEV_JSON}: {exc}")
    return {}


def add_spawn_cluster(
    entities: list[str],
    classname: str,
    cx: float,
    cy: float,
    z: float,
    yaw: float,
    count: int = 8,
    spacing: float = 72.0,
    cols: int = 4,
    extra: dict[str, object] | None = None,
    comment: str = "",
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
            props: dict[str, object] = {
                "classname": classname,
                "origin": f"{fmt(ox)} {fmt(oy)} {fmt(z + 28)}",
                "angle": fmt(yaw),
            }
            if extra:
                props.update(extra)
            entities.append(entity_block(props, comment=comment if idx == 0 else ""))
            idx += 1


def load_heightfield_sampler():
    """Load the 4x4 16-bit PNG heightfield tiles into a bilinear sample_terrain_z(x, y) function."""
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
        v = (v00 * (1 - tx) + v10 * tx) * (1 - ty) + (v01 * (1 - tx) + v11 * tx) * ty
        return min_z + v * scale

    return sample


def build_map() -> str:
    sampler = load_heightfield_sampler()

    def ground_z(x: float, y: float, fallback: float = 64.0) -> float:
        return sampler(x, y) if sampler is not None else fallback

    def footprint_min_z(cx: float, cy: float, half_x: float, half_y: float, fallback: float = 64.0) -> float:
        if sampler is None:
            return fallback
        pts = [
            (cx, cy),
            (cx - half_x, cy - half_y),
            (cx + half_x, cy - half_y),
            (cx - half_x, cy + half_y),
            (cx + half_x, cy + half_y),
        ]
        return min(sampler(px, py) for px, py in pts)

    def site_z(x: float, y: float, default_z: float) -> float:
        return ground_z(x, y, default_z)

    world_brushes: list[str] = []
    entities: list[str] = []

    # ------------------------------------------------------------------
    # 1. ALLIES HQ: NUKAN SEAPLANE BASE (South Peninsula)
    # ------------------------------------------------------------------
    z_apron = site_z(-8800, -16200, 64.0)
    # West & East Concrete Seaplane Ramps (apron south edge Y=-17600 down to Y=-19000, +56 -> -96)
    world_brushes.append(ramp_south_brush(-10640, -9360, -19000, -17600, -96, 56, 32, TEX_CONCRETE))
    world_brushes.append(ramp_south_brush(-7840, -6560, -19000, -17600, -96, 56, 32, TEX_CONCRETE))
    # Seaplane Central Pier & Kokuso Crane / Coal Docks
    world_brushes.extend(pier_brushes(-8600, -18700, 256, 2200, 64, -224))
    world_brushes.extend(pier_brushes(-4600, -17900, 320, 1800, 64, -224))
    world_brushes.extend(pier_brushes(-3600, -17600, 256, 1400, 64, -224))
    # Seaplane HQ & Hangar use authored ijn_seaplane_hq.glb + jp_navy_warehouse.glb below

    # Tunnel 2: Seaplane Underground Aircraft Storage Cavern (960x960x224u) + Diesel Vault Flank
    z_cav = site_z(-9200, -14400, 72.0)
    z_t2_exit = site_z(-7000, -13200, 160.0)
    world_brushes.extend(tunnel_box_segment(-9680, -14400, -8720, -13440, z_cav, 224, 32, open_ends="y"))
    # Rear service drift heading East to Diesel Vault & Hillside Exit (continuous end-to-end)
    world_brushes.extend(tunnel_box_segment(-8720, -13720, -7000, -13520, z_cav, 144, 24, open_ends="x"))
    world_brushes.extend(stairs_brushes_x(-7400, -7000, -13720, -13520, z_cav, z_t2_exit, 8, TEX_CONCRETE))

    # ------------------------------------------------------------------
    # 2. STAGE 1: OIL TANK FARM, DUBLON TOWN, HARBOR SEAWALL, NENENGUA AA
    # ------------------------------------------------------------------
    z_oil = site_z(-6400, -9600, 192.0)
    # Main Fuel Dock
    world_brushes.extend(pier_brushes(-3600, -11000, 288, 1600, 64, -224))
    # 3 Oil Tank Farm Structures: 2 intact oil_tank_10000t + 1 bomb-breached walkable oil_tank_10000t_damaged
    # (placed as misc_gltf_prop below; concrete blast berms grounded directly to terrain)
    for tx, ty in ((-7100, -9800), (-5800, -9000), (-6400, -10400)):
        tz = ground_z(tx, ty, z_oil)
        world_brushes.append(box_brush(tx - 512, ty - 512, tz - 16, tx - 480, ty + 512, tz + 48, TEX_CONCRETE))
        world_brushes.append(box_brush(tx + 480, ty - 512, tz - 16, tx + 512, ty + 512, tz + 48, TEX_CONCRETE))

    # Dublon Town Waterfront Quay (buildings use authored jp_shop_house, jp_navy_warehouse, jp_school_municipal, dublon_catholic_church below)
    z_town = site_z(1400, -4800, 96.0)
    world_brushes.append(box_brush(-400, -5600, -64, 5000, -5400, z_town, TEX_STONE))

    # 1928 Chuuk Civil Hospital (chuuk_civil_hospital.glb) & Truk Shinto Shrine Grand Staircase (truk_shinto_shrine.glb + truk_torii_gate.glb)
    z_civil = site_z(6200, -1600, 224.0)
    z_shrine = site_z(9200, -2800, 480.0)
    world_brushes.extend(stairs_brushes_x(8000, 8700, -2864, -2736, ground_z(8000, -2800, 240.0), z_shrine, 16, TEX_STONE))

    # Tunnel 5: Nenengua Road Seven Shelter Caves (recessed alcoves grounded directly to terrain along switchback)
    cave_coords: list[tuple[float, float, float]] = []
    for i in range(7):
        cx_cave = 11600 + i * 420
        cy_cave = -2200 + i * 130
        cz_cave = ground_z(cx_cave, cy_cave, 700 + i * 58)
        cave_coords.append((cx_cave, cy_cave, cz_cave))
        world_brushes.extend(tunnel_box_segment(cx_cave - 64, cy_cave + 64, cx_cave + 64, cy_cave + 256, cz_cave, 112, 20, open_ends="y", tex=TEX_STONE))
        # Seal rear wall of each cliff shelter alcove so none open into the void
        world_brushes.append(box_brush(cx_cave - 84, cy_cave + 256, cz_cave - 20, cx_cave + 84, cy_cave + 280, cz_cave + 132, TEX_STONE))

    # Nenengua Hilltop 12.7 cm Type 89 AA Battery uses authored aa_gun_revetment.glb + gun_type89_127mm.glb below
    z_aa = site_z(15600, -1200, 1280.0)

    # ------------------------------------------------------------------
    # 3. STAGE 2: MWANON BAY, KUCHUA CAUSEWAY, 100M TUNNEL, RORO HQ, WEST COVE
    # ------------------------------------------------------------------
    # Kuchua Stone Causeway (Permanent South & North Abutments; 1024u center gap for kuchua_causeway)
    world_brushes.append(box_brush(-1712, 2150, -224, -1488, 5288, 80, TEX_STONE, top_tex=TEX_CONCRETE))
    world_brushes.append(box_brush(-1712, 6312, -224, -1488, 9600, 80, TEX_STONE, top_tex=TEX_CONCRETE))
    # Smooth 48u ramp up from north causeway deck (+80) onto 4th Fleet Gatehouse apron (+128)
    world_brushes.append(ramp_south_brush(-1712, -1488, 9600, 9840, 80, 128, 32, TEX_CONCRETE))
    # Passing bays & waist-high sandbag cover along the Causeway
    for py in (2600, 3800, 4800, 6800, 8000, 9000):
        world_brushes.append(box_brush(-1776, py - 128, 64, -1424, py + 128, 80, TEX_STONE))
        world_brushes.append(box_brush(-1776, py - 128, 80, -1752, py + 128, 120, TEX_SANDBAG))
        world_brushes.append(box_brush(-1448, py - 128, 80, -1424, py + 128, 120, TEX_SANDBAG))

    # Permanent stone jetty heads for optional Bay Footbridges West & East
    world_brushes.append(box_brush(-6864, 4600, -128, -6736, 4900, 32, TEX_STONE))
    world_brushes.append(box_brush(-6864, 5500, -128, -6736, 5800, 32, TEX_STONE))
    world_brushes.append(box_brush(5136, 5800, -128, 5264, 6100, 32, TEX_STONE))
    world_brushes.append(box_brush(5136, 6700, -128, 5264, 7000, 32, TEX_STONE))

    # Tunnel 1: 100 m+ Flooded Communications Tunnel — custom Central Generator Hall + N-S connector
    # (East-West straight galleries use modular tunnel_vault_straight.glb + tunnel_arch_portal_med.glb!)
    z_t1 = site_z(-3400, 900, 128.0)
    world_brushes.extend(tunnel_box_segment(-4928, 900, -4672, 2900, z_t1, 136, 24, open_ends="y"))
    # Seal south & north end caps of N-S Generator Hall cleanly beyond E-W vault junctions
    world_brushes.append(box_brush(-4952, 876, z_t1 - 24, -4648, 900, z_t1 + 160, TEX_CONCRETE_ALT))
    world_brushes.append(box_brush(-4952, 2900, z_t1 - 24, -4648, 2924, z_t1 + 160, TEX_CONCRETE_ALT))

    # Tunnel 3: Roro IJA 52nd Division Underground HQ — custom subterranean War Room
    # (East, South & North drifts use modular cave_drift_straight.glb + cave_portal_basalt.glb!)
    z_roro = site_z(-11800, 5800, 384.0)
    world_brushes.extend(tunnel_box_segment(-13700, 5360, -13100, 5840, z_roro, 128, 24, open_ends="x", tex=TEX_STONE))
    # Seal west end wall of Roro War Room
    world_brushes.append(box_brush(-13724, 5336, z_roro - 24, -13700, 5864, z_roro + 152, TEX_STONE))

    # West Submarine Cove Pier (360-degree West Sea boat flank!)
    world_brushes.extend(pier_brushes(-18200, 4200, 1400, 256, 64, -224))

    # ------------------------------------------------------------------
    # 4. STAGE 3: 4TH FLEET CITADEL, CIPHER HEIST & NAVAL HOSPITAL
    # ------------------------------------------------------------------
    # 4th Fleet Naval HQ uses authored 2-story ijn_4th_fleet_hq.glb below (2nd floor at z_hq + 144 = 400)
    z_hq = site_z(-2000, 13200, 256.0)

    # Mwanon Bay Signal Pier (Cipher Books Extraction Zone — accessible by foot, jeep & all 3 boat classes!)
    world_brushes.extend(pier_brushes(1400, 9800, 320, 1600, 72, -224))
    # Axis North Pier & Hospital Pier
    world_brushes.extend(pier_brushes(-4600, 12400, 288, 1500, 64, -224))
    world_brushes.extend(pier_brushes(8600, 12600, 288, 1500, 64, -224))

    # Tunnel 4: 4th Fleet Hilltop Air-Raid Bunker — staircase climbing to Axis Citadel
    # (Main vaulted gallery uses modular tunnel_vault_straight.glb + tunnel_arch_portal_med.glb!)
    z_t4 = 512.0
    z_citadel = site_z(-4400, 17400, 720.0)
    world_brushes.extend(stairs_brushes_x(-4400, -3680, 15400, 15600, z_t4, z_citadel, 13, TEX_CONCRETE))
    # Seal north end wall of Tunnel 4 vault behind the Citadel stairs
    world_brushes.append(box_brush(-3704, 15624, z_t4 - 24, -3496, 15648, z_t4 + 160, TEX_CONCRETE_ALT))

    # 4th Fleet Naval Hospital uses 3x authored NIDS-blueprint ijn_hospital_ward.glb below
    z_hosp = site_z(10400, 15200, 320.0)

    # NE Shoreline Concrete Pillbox (rear wall is func_explosive destroyed by Event #7!)
    z_pb = site_z(15200, 17800, 96.0)
    world_brushes.append(box_brush(15128, 17728, z_pb, 15272, 17872, z_pb + 16, TEX_CONCRETE))
    world_brushes.append(box_brush(15128, 17728, z_pb + 88, 15272, 17872, z_pb + 104, TEX_CONCRETE))
    world_brushes.append(box_brush(15128, 17854, z_pb + 16, 15272, 17872, z_pb + 88, TEX_CONCRETE))  # North sea face
    world_brushes.append(box_brush(15254, 17728, z_pb + 16, 15272, 17854, z_pb + 88, TEX_CONCRETE))  # East face

    # Worldspawn entity
    entities.append(
        entity_block(
            {
                "classname": "worldspawn",
                "message": "Dublon Island",
                "sky": "textures/dublon/tropical_sky",
                "sun_direction": "-0.46 0.30 -0.835",
                "sun_color": "255 245 224",
                "sun_intensity": "3.2",
                "ambient_color": "56 76 92",
                "egw_command_map": "auto",
                "egw_defending_team": "axis",
                "egw_win_objectives": "citadel_bunker_collapse;hospital_munitions_dump;cipher_extraction",
            },
            brushes=world_brushes,
            comment="Worldspawn: Dublon Island permanent docks, ramps, causeway, greybox structures & 5 tunnels",
        )
    )

    # ------------------------------------------------------------------
    # 5. TERRAIN CUTOUTS & INTERIOR PROBES (STRICTLY INSIDE PORTAL COLLARS!)
    # Every cutout AABB is strictly narrower than its sealing portal headwall/wing-walls
    # so zero terrain holes or void gaps are ever visible outside a portal mouth.
    # ------------------------------------------------------------------
    cutouts = [
        # Tunnel 1 (medium concrete portals 208u wide -> 112x96u cutout strictly inside mouth)
        ("cutout_t1_south", -3408, 912, z_t1 - 8, -3312, 1024, z_t1 + 136),
        ("cutout_t1_north", -6288, 2776, z_t1 - 8, -6192, 2888, z_t1 + 136),
        # Tunnel 2 (large 384u cavern portal -> 224x112u cutout strictly inside steel blast door arch)
        ("cutout_t2_cavern", -9312, -14480, z_cav - 8, -9088, -14368, z_cav + 208),
        ("cutout_t2_exit", -7024, -13676, z_t2_exit - 8, -6928, -13564, z_t2_exit + 136),
        # Tunnel 3 (basalt cave portals 160u wide -> 96x96u cutout strictly inside rock headwall)
        ("cutout_t3_east", -12224, 5552, z_roro - 8, -12128, 5648, z_roro + 120),
        ("cutout_t3_south", -13448, 4544, z_roro - 8, -13352, 4640, z_roro + 120),
        ("cutout_t3_north", -13448, 6464, z_roro - 8, -13352, 6560, z_roro + 120),
        # Tunnel 4 (medium concrete portals at both South HQ entry AND Upper Citadel exit!)
        ("cutout_t4_south", -3656, 14512, z_t4 - 8, -3544, 14608, z_t4 + 136),
        ("cutout_t4_citadel_exit", -4480, 15444, z_citadel - 8, -4384, 15556, z_citadel + 136),
    ]
    for name, x0, y0, z0, x1, y1, z1 in cutouts:
        entities.append(
            entity_block(
                {"classname": "func_terrain_cutout", "targetname": name},
                brushes=[box_brush(x0, y0, z0, x1, y1, z1, TEX_TRIGGER)],
            )
        )
    # Subterranean lighting probes inside main tunnels
    probes = [
        ("probe_t1_comms", -6200, 900, z_t1, -3400, 2900, z_t1 + 160),
        ("probe_t2_cavern", -9680, -14400, z_cav, -7000, -13440, z_cav + 240),
        ("probe_t3_roro", -13700, 4600, z_roro, -12200, 6500, z_roro + 144),
        ("probe_t4_citadel", -4400, 14600, z_t4, -3400, 15800, 848),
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

    # Tunnel 1 (100m Comms Tunnel): South & North algae-stained portals + interior vault ribs + blast baffles
    add_prop("models/dublon/tunnels/tunnel_arch_portal_med.glb", -3320, 968, z_t1, yaw=0)
    add_prop("models/dublon/tunnels/tunnel_blast_baffle.glb", -3560, 968, z_t1, yaw=0)
    for vx in (-3656, -3912, -4168, -4424, -4680):
        add_prop("models/dublon/tunnels/tunnel_vault_straight.glb", vx, 968, z_t1, yaw=0)
    add_prop("models/dublon/tunnels/tunnel_vault_t_junction.glb", -4800, 1900, z_t1, yaw=90)
    for vx in (-4928, -5184, -5440, -5696, -5952):
        add_prop("models/dublon/tunnels/tunnel_vault_straight.glb", vx, 2832, z_t1, yaw=0)
    add_prop("models/dublon/tunnels/tunnel_blast_baffle.glb", -6040, 2832, z_t1, yaw=180)
    add_prop("models/dublon/tunnels/tunnel_arch_portal_med.glb", -6280, 2832, z_t1, yaw=180)

    # Tunnel 2 (Seaplane Underground Aircraft Storage Cavern): giant steel-door arch portal + diesel tanks + hillside exit
    add_prop("models/dublon/tunnels/tunnel_arch_portal_large.glb", -9200, -14496, z_cav, yaw=270, lod1_dist=4096)
    add_prop("models/dublon/tunnels/underground_fuel_tank.glb", -8100, -13620, z_cav, yaw=0)
    add_prop("models/dublon/tunnels/underground_fuel_tank.glb", -7800, -13620, z_cav, yaw=0)
    add_prop("models/dublon/tunnels/tunnel_arch_portal_med.glb", -6920, -13620, 160, yaw=0)

    # Tunnel 3 (Roro IJA 52nd Div Underground HQ): 3 basalt portals + timber-shored drifts
    add_prop("models/dublon/tunnels/cave_portal_basalt.glb", -12136, 5600, z_roro, yaw=0)
    for dx in (-12328, -12520, -12712, -12904):
        add_prop("models/dublon/tunnels/cave_drift_straight.glb", dx, 5600, z_roro, yaw=0)
    add_prop("models/dublon/tunnels/cave_portal_basalt.glb", -13400, 4536, z_roro, yaw=270)
    for dy in (4728, 4920, 5112):
        add_prop("models/dublon/tunnels/cave_drift_straight.glb", -13400, dy, z_roro, yaw=90)
    add_prop("models/dublon/tunnels/cave_portal_basalt.glb", -13400, 6564, z_roro, yaw=90)
    for dy in (6000, 6192, 6384):
        add_prop("models/dublon/tunnels/cave_drift_straight.glb", -13400, dy, z_roro, yaw=90)

    # Tunnel 4 (4th Fleet Hilltop Air-Raid Bunker): vaulted concrete portals at BOTH south & Citadel exits
    add_prop("models/dublon/tunnels/tunnel_arch_portal_med.glb", -3600, 14520, z_t4, yaw=270)
    for vy in (14728, 14984, 15240, 15496):
        add_prop("models/dublon/tunnels/tunnel_vault_straight.glb", -3600, vy, z_t4, yaw=90)
    add_prop("models/dublon/tunnels/tunnel_arch_portal_med.glb", -4460, 15500, z_citadel, yaw=180)

    # Tunnel 5 (Nenengua Road Seven Shelter Caves): 7 basalt portals grounded directly to switchback terrain
    for cx_cave, cy_cave, cz_cave in cave_coords:
        add_prop("models/dublon/tunnels/cave_portal_basalt.glb", cx_cave, cy_cave + 16, cz_cave, yaw=270)

    # ------------------------------------------------------------------
    # 5c. BATCH 3B MILITARY FORTIFICATIONS & LANDMARK STRUCTURES (DIRECT TERRAIN GROUNDING)
    # ------------------------------------------------------------------
    # Oil Tank Farm: 2 intact 10,000-ton tanks + 1 bomb-breached walkable damaged tank
    add_prop("models/dublon/props/oil_tank_10000t.glb", -7100, -9800, footprint_min_z(-7100, -9800, 360, 360, z_oil), yaw=0, lod1_dist=4096)
    add_prop("models/dublon/props/oil_tank_10000t.glb", -5800, -9000, footprint_min_z(-5800, -9000, 360, 360, z_oil), yaw=120, lod1_dist=4096)
    add_prop("models/dublon/props/oil_tank_10000t_damaged.glb", -6400, -10400, footprint_min_z(-6400, -10400, 360, 360, z_oil), yaw=30, lod1_dist=4096)

    # Nenengua 12.7 cm Type 89 AA Battery: 4 circular concrete gun revetments + 3 twin 12.7 cm mounts (1 authentic empty pit)
    aa_pits = [
        (15100, -1500, 225, True),
        (15600, -1500, 250, True),
        (15100, -800, 180, True),
        (15600, -800, 135, False),
    ]
    for gx, gy, gyaw, has_gun in aa_pits:
        gz = footprint_min_z(gx, gy, 150, 150, z_aa)
        add_prop("models/dublon/props/aa_gun_revetment.glb", gx, gy, gz, yaw=gyaw, lod1_dist=3584)
        if has_gun:
            # Gun sits on the recessed steel pit ring at gz - 12 per Batch 3B spec
            add_prop("models/dublon/props/gun_type89_127mm.glb", gx, gy, gz - 12, yaw=gyaw, lod1_dist=3072)

    # Coastal IJN Concrete Pillboxes guarding strategic landing beaches, piers & approaches
    pillboxes = [
        (-4800, -17200, 270),   # Seaplane East Pier / Crane overlook
        (4900, -5500, 225),     # Dublon Harbor Seawall west flank
        (5500, -5300, 315),     # Dublon Harbor Seawall east flank
        (-1350, 10250, 225),    # 4th Fleet Gatehouse east casemate
        (-1850, 10250, 315),    # 4th Fleet Gatehouse west casemate
        (-17400, 4400, 180),    # West Submarine Cove beachhead defense
        (8900, 13400, 225),     # Hospital Pier cove guard
        (-4900, 13200, 270),    # Axis North Pier guard
    ]
    for px, py, pyaw in pillboxes:
        pz = footprint_min_z(px, py, 72, 72, 64.0)
        add_prop("models/dublon/props/ijn_pillbox.glb", px, py, pz, yaw=pyaw, lod1_dist=3072)

    # Tactical Military Dressing (grounded directly to terrain/decks!)
    add_prop("models/dublon/props/radio_mast.glb", -1450, 1050, ground_z(-1450, 1050, 256), yaw=0, lod1_dist=4096)
    add_prop("models/dublon/props/radio_mast.glb", -650, 1050, ground_z(-650, 1050, 256), yaw=45, lod1_dist=4096)
    add_prop("models/dublon/props/field_generator.glb", -4720, 1960, z_t1, yaw=90, lod1_dist=2048)
    add_prop("models/dublon/props/field_generator.glb", 15900, -1400, ground_z(15900, -1400, z_aa), yaw=0, lod1_dist=2048)
    for cx, cy, cyaw in (
        (-10600, -15500, 0),
        (15350, -1150, 90),
        (-11500, 5500, 45),
        (-4800, 16600, 0),
    ):
        add_prop("models/dublon/props/camo_net_canopy.glb", cx, cy, ground_z(cx, cy, 64.0), yaw=cyaw, lod1_dist=3072)
    for sx, sy, deck_z, syaw in (
        (-8600, -18200, 64.0, 0), (-4600, -17500, 64.0, 90),
        (-3600, -10600, 64.0, 45), (1200, -5200, None, 0),
        (1800, -5200, None, 90), (-11600, 6000, None, 30),
        (1400, 9600, 72.0, 0), (10400, 15000, None, 45),
    ):
        sz = deck_z if deck_z is not None else ground_z(sx, sy, 64.0)
        sz_d = deck_z if deck_z is not None else ground_z(sx + 72, sy + 24, sz)
        add_prop("models/dublon/props/supply_crate.glb", sx, sy, sz, yaw=syaw, lod1_dist=2048)
        add_prop("models/dublon/props/fuel_drum.glb", sx + 72, sy + 24, sz_d, yaw=syaw, lod1_dist=2048)

    # ------------------------------------------------------------------
    # 5d. BATCH 4A & 4B ENTERABLE SIGNATURE BUILDINGS & MARITIME PROPS (4-CORNER GROUNDED!)
    # ------------------------------------------------------------------
    def add_building(model: str, bx: float, by: float, hx: float, hy: float, yaw: float = 0.0, lod1_dist: float = 4096.0) -> float:
        bz = footprint_min_z(bx, by, hx, hy, 64.0)
        add_prop(model, bx, by, bz, yaw=yaw, lod1_dist=lod1_dist)
        return bz

    # Nukan Seaplane Base (Allies HQ): Seaplane HQ + Assembly Hangar + Wharf Crane + Wrecked Jake Floatplane
    add_building("models/dublon/buildings/ijn_seaplane_hq.glb", -11600, -16200, 200, 290, yaw=90)
    add_building("models/dublon/buildings/jp_navy_warehouse.glb", -6800, -16200, 384, 160, yaw=0)
    add_prop("models/dublon/props/wharf_crane_10t.glb", -4600, -18500, 64, yaw=180, lod1_dist=4096)
    add_prop("models/dublon/props/seaplane_wreck_jake.glb", -8800, -16750, ground_z(-8800, -16750, z_apron), yaw=35, lod1_dist=3584)

    # Dublon Town & Kinchubu Naval Waterfront: Shop Houses, Warehouses, School & Catholic Church
    for bx, by, byaw in (
        (600, -4400, 0),
        (1400, -4000, 0),
        (2200, -4400, 0),
        (800, -5100, 180),
        (2200, -5100, 180),
    ):
        add_building("models/dublon/buildings/jp_shop_house.glb", bx, by, 160, 128, yaw=byaw, lod1_dist=3584)
    add_building("models/dublon/buildings/jp_school_municipal.glb", 0, -4600, 320, 144, yaw=0)
    add_building("models/dublon/buildings/dublon_catholic_church.glb", 3000, -4800, 256, 144, yaw=0)
    add_building("models/dublon/buildings/jp_navy_warehouse.glb", 4000, -5100, 384, 160, yaw=0)

    # 1928 Chuuk Civil Hospital + Gate Pillars + Truk Shinto Shrine + Torii Gate
    add_building("models/dublon/buildings/chuuk_civil_hospital.glb", 6200, -1600, 384, 176, yaw=0)
    add_prop("models/dublon/props/jp_gate_pillars.glb", 6200, -2060, footprint_min_z(6200, -2060, 144, 24, z_civil), yaw=0, lod1_dist=3072)
    add_building("models/dublon/buildings/truk_shinto_shrine.glb", 9200, -2800, 144, 120, yaw=270)
    add_prop("models/dublon/buildings/truk_torii_gate.glb", 8780, -2800, footprint_min_z(8780, -2800, 24, 80, z_shrine), yaw=90, lod1_dist=3584)

    # Comms Ridge Concrete Admin Bunker & Roro IJA 52nd Div HQ Village Compound
    add_building("models/dublon/buildings/ijn_seaplane_hq.glb", -1000, 1280, 288, 192, yaw=0)
    add_building("models/dublon/buildings/jp_shop_house.glb", -11800, 6360, 160, 128, yaw=0, lod1_dist=3584)
    add_building("models/dublon/buildings/jp_navy_warehouse.glb", -11150, 5800, 160, 384, yaw=90)

    # 4th Fleet Naval HQ (2-story Cipher Books landmark) + Gate Pillars + Axis Citadel Command Block
    z_hq_actual = add_building("models/dublon/buildings/ijn_4th_fleet_hq.glb", -2000, 13200, 416, 224, yaw=0)
    add_prop("models/dublon/props/jp_gate_pillars.glb", -1600, 10680, footprint_min_z(-1600, 10680, 144, 24, 128), yaw=0, lod1_dist=3072)
    add_building("models/dublon/buildings/ijn_seaplane_hq.glb", -4400, 18000, 288, 192, yaw=0)

    # 4th Fleet Naval Hospital: 3x NIDS Blueprint Enterable Ward Pavilions
    for hx, hy, hyaw in ((9800, 15650, 0), (10950, 15650, 0), (10400, 14650, 0)):
        add_building("models/dublon/buildings/ijn_hospital_ward.glb", hx, hy, 512, 200, yaw=hyaw)

    # ------------------------------------------------------------------
    # 6. ALL 3 STAGES: OBJECTIVES, CAPTURE FLAGS, CARRYABLES & DROPOFF
    # ------------------------------------------------------------------
    s1_reqs = "oil_tank_inferno;seawall_breach;aa_battery_sabotage"
    s2_reqs = "causeway_gatehouse;roro_hq_collapse"

    objectives: list[dict[str, object]] = [
        # Stage 1 (3 parallel destructibles)
        {
            "classname": "egw_objective",
            "objective_id": "oil_tank_inferno",
            "objective_name": "10,000-Ton Oil Tank Manifold",
            "origin": f"-6000 -9600 {fmt(ground_z(-6000, -9600, z_oil))}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "model_built": "models/dublon/props/oil_depot_pumps.glb",
            "model_destroyed": "models/dublon/props/oil_depot_pumps_destroyed.glb",
            "solid_boxes": "-96 -64 0 96 64 96",
            "solid_boxes_destroyed": "-96 -64 0 96 64 40",
            "on_destroyed_target": "ev1_oil_relay",
            "announce_destroyed": "Allies have blown the 10,000-Ton Oil Tank Manifold!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "seawall_breach",
            "objective_name": "Dublon Harbor Seawall & Boom Gate",
            "origin": "5200 -5400 64",
            "angle": "90",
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
            "origin": f"15900 -1000 {fmt(ground_z(15900, -1000, z_aa))}",
            "angle": "180",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "effect": "radar_intel",
            "radius": "192",
            "model_built": "models/dublon/props/aa_fire_control.glb",
            "model_destroyed": "models/dublon/props/aa_fire_control_destroyed.glb",
            "solid_boxes": "-96 -96 0 96 96 144",
            "solid_boxes_destroyed": "-96 -96 0 96 96 44",
            "on_destroyed_target": "ev3_aa_relay",
            "announce_destroyed": "Allies sabotaged the Nenengua 12.7cm AA Battery!",
        },
        # Stage 2 (Constructible bridges, Optional tunnel flood, 2 Permanent breaches)
        {
            "classname": "egw_objective",
            "objective_id": "kuchua_causeway",
            "objective_name": "Kuchua Stone Causeway Center Span",
            "origin": "-1600 5800 80",
            "angle": "90",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "bridge",
            "radius": "256",
            "build_time_ms": "15000",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublon/props/kuchua_bridge_span.glb",
            "model_unbuilt": "models/dublon/props/kuchua_bridge_span_destroyed.glb",
            "model_destroyed": "models/dublon/props/kuchua_bridge_span_destroyed.glb",
            "solid_boxes": "-512 -112 -24 512 112 0;-512 -112 0 512 -96 36;-512 96 0 512 112 36",
            "announce_built": "Allies have rebuilt the Kuchua Stone Causeway span!",
            "announce_destroyed": "Axis engineers have blown the Kuchua Stone Causeway!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "bay_footbridge_w",
            "objective_name": "West Mangrove Footbridge",
            "origin": "-6800 5200 -40",
            "angle": "90",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "bridge",
            "radius": "192",
            "build_time_ms": "10000",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublon/props/assault_footbridge.glb",
            "model_unbuilt": "models/dublon/props/assault_footbridge_unbuilt.glb",
            "solid_boxes": "-300 -48 60 300 48 72",
        },
        {
            "classname": "egw_objective",
            "objective_id": "bay_footbridge_e",
            "objective_name": "East Reef Footbridge",
            "origin": "5200 6400 -40",
            "angle": "90",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "bridge",
            "radius": "192",
            "build_time_ms": "10000",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublon/props/assault_footbridge.glb",
            "model_unbuilt": "models/dublon/props/assault_footbridge_unbuilt.glb",
            "solid_boxes": "-300 -48 60 300 48 72",
        },
        {
            "classname": "egw_objective",
            "objective_id": "comms_sluice_valve",
            "objective_name": "100m Comms Tunnel Sea-Sluice Valve",
            "origin": f"-4800 1900 {fmt(z_t1)}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "satchel": "1",
            "radius": "160",
            "requires_objectives": s1_reqs,
            "solid_boxes": "-48 -32 0 48 32 96",
            "on_destroyed_target": "ev4_flood_relay",
            "announce_destroyed": "WARNING: The 100m Comms Tunnel sea-sluice has been blown — tunnel flooding!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "causeway_gatehouse",
            "objective_name": "4th Fleet Stone Gatehouse",
            "origin": "-1600 10400 128",
            "angle": "90",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s1_reqs,
            "solid_boxes": "-32 -144 0 32 144 128",
            "announce_destroyed": "Allies have breached the 4th Fleet Stone Gatehouse!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "roro_hq_collapse",
            "objective_name": "Roro IJA 52nd Div Underground HQ Pillars",
            "origin": f"-13400 5600 {fmt(z_roro)}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s1_reqs,
            "solid_boxes": "-64 -64 0 64 64 120",
            "on_destroyed_target": "ev5_roro_relay",
            "announce_destroyed": "Roro Underground HQ pillars blown — EVACUATE! Tunnel cave-in in 5 seconds!",
        },
        # Stage 3 (Win Objectives 1/3 and 2/3)
        {
            "classname": "egw_objective",
            "objective_id": "citadel_bunker_collapse",
            "objective_name": "4th Fleet Hilltop Command Bunker",
            "origin": f"-3600 15000 {fmt(z_t4)}",
            "angle": "0",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s2_reqs,
            "solid_boxes": "-80 -80 0 80 80 120",
            "on_destroyed_target": "ev6_citadel_relay",
            "announce_destroyed": "Allies collapsed the 4th Fleet Command Bunker — the Radio Mast is falling!",
        },
        {
            "classname": "egw_objective",
            "objective_id": "hospital_munitions_dump",
            "objective_name": "Naval Hospital Munitions & Rail Depot",
            "origin": f"13200 16800 {fmt(ground_z(13200, 16800, z_hosp))}",
            "angle": "30",
            "kind": "destructible",
            "team": "axis",
            "rebuildable": "0",
            "radius": "192",
            "requires_objectives": s2_reqs,
            "solid_boxes": "-96 -64 0 96 64 96",
            "on_destroyed_target": "ev7_rail_relay",
            "announce_destroyed": "Allies detonated the Naval Hospital Munitions Rail Depot!",
        },
        # Constructible Command Posts (All stages — grounded to exact terrain Z!)
        {
            "classname": "egw_objective",
            "objective_id": "cp_oil_depot",
            "objective_name": "Oil Depot Command Post",
            "origin": f"-6800 -9200 {fmt(ground_z(-6800, -9200, z_oil))}",
            "angle": "45",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "command_post",
            "radius": "160",
            "model_built": "models/dublon/props/command_post.glb",
            "model_unbuilt": "models/dublon/props/command_post_unbuilt.glb",
            "solid_boxes": "-64 -48 0 64 48 80",
        },
        {
            "classname": "egw_objective",
            "objective_id": "cp_roro",
            "objective_name": "Roro Village Command Post",
            "origin": f"-11800 5800 {fmt(ground_z(-11800, 5800, z_roro))}",
            "angle": "90",
            "kind": "constructible",
            "team": "allies",
            "rebuildable": "1",
            "effect": "command_post",
            "radius": "160",
            "requires_objectives": s1_reqs,
            "model_built": "models/dublon/props/command_post.glb",
            "model_unbuilt": "models/dublon/props/command_post_unbuilt.glb",
            "solid_boxes": "-64 -48 0 64 48 80",
        },
        {
            "classname": "egw_objective",
            "objective_id": "cp_navy_hq",
            "objective_name": "Kuchua North Command Post",
            "origin": f"-1200 13200 {fmt(ground_z(-1200, 13200, z_hq))}",
            "angle": "180",
            "kind": "constructible",
            "team": "axis",
            "rebuildable": "1",
            "effect": "command_post",
            "radius": "160",
            "requires_objectives": s2_reqs,
            "model_built": "models/dublon/props/command_post.glb",
            "model_unbuilt": "models/dublon/props/command_post_unbuilt.glb",
            "solid_boxes": "-64 -48 0 64 48 80",
        },
    ]
    for obj in objectives:
        entities.append(entity_block(obj))

    # Stage 3 Win Objective 3/3: 2x Combined Fleet Cipher Books (on 4th Fleet HQ 2nd-floor chart table) + Signal Pier Dropoff
    for idx, ox in ((1, -2040), (2, -1960)):
        entities.append(
            entity_block(
                {
                    "classname": "egw_carryable",
                    "objective_id": f"cipher_book_{idx}",
                    "carryable_id": "cipher_books",
                    "objective_name": f"Combined Fleet Cipher Book #{idx}",
                    "team": "allies",
                    "model": "models/dublon/props/ijn_cipher_books.glb",
                    "origin": f"{ox} 13200 {fmt(z_hq_actual + 176)}",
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
            "initial_team": "axis",
            "lock_team": "allies",
            "lock_on_objectives": s1_reqs,
            "model_axis": "models/dublon/props/flagpole_axis.glb",
            "model_allies": "models/dublon/props/flagpole_allies.glb",
            "model_neutral": "models/dublon/props/flagpole_neutral.glb",
            "origin": f"1400 -4800 {fmt(ground_z(1400, -4800, z_town))}",
            "radius": "112",
        },
        {
            "classname": "egw_capture_flag",
            "flag_id": "flag_comms_ridge",
            "flag_name": "Comms Ridge Courtyard",
            "initial_team": "axis",
            "lock_team": "allies",
            "requires_objectives": s1_reqs,
            "lock_on_objectives": s2_reqs,
            "model_axis": "models/dublon/props/flagpole_axis.glb",
            "model_allies": "models/dublon/props/flagpole_allies.glb",
            "model_neutral": "models/dublon/props/flagpole_neutral.glb",
            "origin": f"-1000 800 {fmt(ground_z(-1000, 800, 256))}",
            "radius": "112",
        },
        {
            "classname": "egw_capture_flag",
            "flag_id": "flag_hospital",
            "flag_name": "Naval Hospital Courtyard",
            "initial_team": "axis",
            "requires_objectives": s2_reqs,
            "model_axis": "models/dublon/props/flagpole_axis.glb",
            "model_allies": "models/dublon/props/flagpole_allies.glb",
            "model_neutral": "models/dublon/props/flagpole_neutral.glb",
            "origin": f"10400 15200 {fmt(ground_z(10400, 15200, z_hosp))}",
            "radius": "112",
        },
    ]
    for fl in flags:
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
            brushes=[box_brush(-6200, -9720, z_oil, -5800, -9480, z_oil + 128, TEX_METAL_DARK)],
        )
    )
    entities.append(
        entity_block(
            {"classname": "trigger_hurt", "targetname": "ev1_oil_fire", "dmg": "25", "spawnflags": "17"},  # Start Off (1) + Slow (16)
            brushes=[box_brush(-6400, -10000, z_oil, -5600, -9200, z_oil + 160, TEX_TRIGGER)],
        )
    )

    # Event #2: Harbor Anti-Boat Boom Detonation (spans Mwanon Bay's deep East Sea entrance Y=1800..5000 at X=11200; sinks below Z=-160)
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev2_boom_relay", "target": "ev2_boom_chains", "origin": "5200 -5400 128"}, comment="Event #2: Harbor Anti-Boat Boom"))
    entities.append(
        entity_block(
            {"classname": "func_door", "targetname": "ev2_boom_chains", "angle": "-2", "speed": "64", "wait": "-1", "lip": "-160"},
            brushes=[box_brush(11120, 1800, -32, 11280, 5000, 48, TEX_METAL)],
        )
    )

    # Event #3: Nenengua AA Magazine Cook-Off & Cliff Landslide
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev3_aa_relay", "target": "ev3_cookoff_1", "origin": f"15900 -1000 {fmt(z_aa + 64)}"}, comment="Event #3: Nenengua AA Cook-Off & Landslide"))
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev3_cookoff_1", "wait": "0.8", "target": "ev3_pit_blast", "origin": f"15600 -1500 {fmt(z_aa + 64)}"}))
    entities.append(
        entity_block(
            {"classname": "func_explosive", "targetname": "ev3_pit_blast", "health": "9999", "dmg": "250", "radius": "384", "target": "ev3_landslide"},
            brushes=[box_brush(15560, -1540, z_aa, 15640, -1460, z_aa + 64, TEX_WOOD)],
        )
    )
    entities.append(
        entity_block(
            {"classname": "func_static", "targetname": "ev3_landslide", "spawnflags": "1"},  # Start Invisible -> blocks Axis upper road
            brushes=[box_brush(13680, 280, 960, 13920, 520, 1120, TEX_RUBBLE)],
        )
    )

    # Event #4: Flooding the 100 m Communications Tunnel (+64u chest/neck-deep!)
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev4_flood_relay", "target": "ev4_flood_delay", "origin": f"-4800 1900 {fmt(z_t1 + 96)}"}, comment="Event #4: Flood 100m Comms Tunnel"))
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev4_flood_delay", "wait": "4.0", "target": "ev4_flood_water", "origin": f"-4800 1900 {fmt(z_t1 + 112)}"}))
    entities.append(
        entity_block(
            {"classname": "func_door", "targetname": "ev4_flood_water", "angle": "-1", "speed": "18", "wait": "-1", "lip": "0"},
            brushes=[
                box_brush(-4800, 900, z_t1 - 54, -3400, 1036, z_t1 + 10, TEX_WATER),
                box_brush(-4928, 1036, z_t1 - 54, -4672, 2764, z_t1 + 10, TEX_WATER),
                box_brush(-6200, 2764, z_t1 - 54, -4800, 2900, z_t1 + 10, TEX_WATER),
            ],
        )
    )
    entities.append(
        entity_block(
            {"classname": "trigger_hurt", "targetname": "ev4_flood_water", "dmg": "200", "spawnflags": "3"},  # Start Off + Once
            brushes=[box_brush(-4928, 1700, z_t1, -4672, 2100, z_t1 + 128, TEX_TRIGGER)],
        )
    )

    # Event #5: Roro IJA Underground HQ Total Cave-In (5s rumble -> instant kill + rubble collapse)
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev5_roro_relay", "target": "ev5_roro_delay", "origin": f"-13400 5600 {fmt(z_roro + 96)}"}, comment="Event #5: Roro Underground HQ Cave-In"))
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev5_roro_delay", "wait": "5.0", "target": "ev5_roro_crush", "origin": f"-13400 5600 {fmt(z_roro + 112)}"}))
    entities.append(
        entity_block(
            {"classname": "trigger_hurt", "targetname": "ev5_roro_crush", "dmg": "999", "spawnflags": "11"},  # Start Off (1) + Once (2) + No Protection (8)
            brushes=[box_brush(-13700, 5360, z_roro, -13100, 5840, z_roro + 128, TEX_TRIGGER)],
        )
    )
    entities.append(
        entity_block(
            {"classname": "func_static", "targetname": "ev5_roro_crush", "spawnflags": "1"},
            brushes=[box_brush(-13680, 5380, z_roro, -13120, 5820, z_roro + 124, TEX_RUBBLE)],
        )
    )

    # Event #6: 4th Fleet Citadel Cave-In & Toppling Steel Radio Mast Bridge
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev6_citadel_relay", "target": "ev6_citadel_exec", "origin": f"-3600 15000 {fmt(z_t4 + 96)}"}, comment="Event #6: Citadel Cave-In & Falling Radio Mast"))
    entities.append(entity_block({"classname": "target_delay", "targetname": "ev6_citadel_exec", "wait": "3.0", "target": "ev6_mast_fall", "origin": f"-3600 15000 {fmt(z_t4 + 112)}"}))
    entities.append(
        entity_block(
            {"classname": "func_static", "targetname": "ev6_mast_fall", "spawnflags": "1"},
            brushes=[box_brush(-3760, 14800, z_t4, -3440, 15200, z_t4 + 124, TEX_RUBBLE)],
        )
    )
    # Hinged Steel Radio Mast (rotates 85 deg on X-axis around origin brush to form a ramp onto HQ balcony!)
    z_mast = ground_z(-2800, 14200, 448)
    entities.append(
        entity_block(
            {"classname": "func_door_rotating", "targetname": "ev6_mast_fall", "distance": "85", "speed": "36", "wait": "-1", "dmg": "500", "spawnflags": "64"},  # X-Axis
            brushes=[
                box_brush(-2832, 14168, z_mast, -2768, 14232, z_mast + 32, TEX_ORIGIN),
                box_brush(-2848, 14168, z_mast, -2752, 14232, z_mast + 832, TEX_METAL),
            ],
            comment="4th Fleet Radio Mast: topples SE onto 4th Fleet HQ 2nd-floor balcony!",
        )
    )

    # Event #7: Naval Hospital Narrow-Gauge Ordnance Rail Chain -> blows rear wall off NE Pillbox
    entities.append(entity_block({"classname": "target_relay", "targetname": "ev7_rail_relay", "target": "ev7_cart_1", "origin": f"13200 16800 {fmt(ground_z(13200, 16800, z_hosp) + 64)}"}, comment="Event #7: Hospital Munitions Rail Chain"))
    for step, (cx, cy, cz_fallback, nxt) in enumerate(
        [
            (13700, 17050, 280, "ev7_cart_2"),
            (14200, 17300, 220, "ev7_cart_3"),
            (14700, 17550, 160, "ev7_pillbox_rear"),
        ],
        start=1,
    ):
        cz = ground_z(cx, cy, cz_fallback)
        entities.append(entity_block({"classname": "target_delay", "targetname": f"ev7_cart_{step}", "wait": "0.5", "target": f"ev7_boom_{step}", "origin": f"{cx} {cy} {fmt(cz + 64)}"}))
        entities.append(
            entity_block(
                {"classname": "func_explosive", "targetname": f"ev7_boom_{step}", "health": "9999", "dmg": "220", "radius": "256", "target": nxt},
                brushes=[box_brush(cx - 32, cy - 24, cz, cx + 32, cy + 24, cz + 48, TEX_METAL_DARK)],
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
    # Allies Stage 1 Rear HQ (bomb-proof Aircraft Storage Cavern + Seaplane Apron)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -9200, -13920, z_cav, 270, count=16, spacing=80, cols=4, extra={"stage": "1"}, comment="Allies HQ Spawns (Aircraft Cavern)")
    add_spawn_cluster(entities, "team_CTF_bluespawn", -10200, -16200, z_apron, 90, count=8, spacing=96, cols=4, extra={"stage": "1"})
    # Stage 1 Contested Forward Flag Spawns (Dublon Town Square)
    add_spawn_cluster(entities, "info_player_deathmatch", 1400, -4600, z_town, 90, count=12, spacing=88, cols=4, extra={"flag_id": "flag_dublon_town", "stage": "1"}, comment="Dublon Town Flag Forward Spawns")
    # Stage 2 Allies Permanent Forward Spawns (Main Fuel Dock / South Town)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -4200, -9600, z_oil, 90, count=16, spacing=88, cols=4, extra={"requires_objectives": s1_reqs, "stage": "2"}, comment="Allies Stage 2 Permanent Forward Spawns")
    # Stage 2 Contested Forward Flag Spawns (Comms Ridge Courtyard)
    add_spawn_cluster(entities, "info_player_deathmatch", -1000, 560, 256, 90, count=12, spacing=88, cols=4, extra={"flag_id": "flag_comms_ridge", "requires_objectives": s1_reqs, "stage": "2"}, comment="Comms Ridge Flag Forward Spawns")
    # Stage 3 Allies Permanent Forward Spawns (4th Fleet Bridgehead & Roro West Bypass)
    add_spawn_cluster(entities, "team_CTF_bluespawn", -1600, 10800, 128, 90, count=12, spacing=88, cols=4, extra={"requires_objectives": s2_reqs, "stage": "3"}, comment="Allies Stage 3 North Bridgehead Spawns")
    add_spawn_cluster(entities, "team_CTF_bluespawn", -11800, 6200, z_roro, 45, count=8, spacing=88, cols=4, extra={"requires_objectives": s2_reqs, "stage": "3"})
    # Stage 3 Contested Forward Flag Spawns (Naval Hospital Courtyard)
    add_spawn_cluster(entities, "info_player_deathmatch", 10400, 14900, z_hosp, 180, count=12, spacing=88, cols=4, extra={"flag_id": "flag_hospital", "requires_objectives": s2_reqs, "stage": "3"}, comment="Naval Hospital Flag Forward Spawns")

    # Axis Defense Spawns (Stage 1 Forward + Axis HQ Citadel & Hospital Bastion)
    add_spawn_cluster(entities, "team_CTF_redspawn", -4400, 17400, 720, 270, count=24, spacing=96, cols=6, extra={"stage": "1"}, comment="Axis HQ Command Citadel Spawns")
    add_spawn_cluster(entities, "team_CTF_redspawn", 15400, -1100, z_aa, 225, count=8, spacing=96, cols=4, extra={"stage": "1"}, comment="Axis Nenengua AA Garrison Spawns")
    add_spawn_cluster(entities, "team_CTF_redspawn", 10800, 15800, z_hosp, 225, count=8, spacing=96, cols=4, extra={"stage": "1"}, comment="Axis Naval Hospital Garrison Spawns")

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
        {"vehicle_role": "tank", "team": "allies", "origin": f"-5600 -9400 {fmt(ground_z(-5600, -9400, z_oil) + 16)}", "angle": "90", "requires_objectives": s1_reqs},
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "2400 -5900 0", "angle": "90", "requires_objectives": s1_reqs},
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "2800 -5900 0", "angle": "90", "requires_objectives": s1_reqs},
        {"vehicle_type": "motor_dinghy", "team": "allies", "origin": "-18800 4200 0", "angle": "90", "requires_objectives": s1_reqs},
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
    # 10. FIXED MG42 EMPLACEMENTS (38 — EXACT FLOOR/TERRAIN Z + 24!) & CABINET PAIRS (20 PAIRS)
    # ------------------------------------------------------------------
    # Tuple: (x, y, explicit_floor_z_or_None_for_terrain, yaw)
    mg_sites: list[tuple[float, float, float | None, float]] = [
        # Seaplane perimeter & Oil Depot approaches
        (-11200, -16600, None, 90), (-6400, -16600, None, 90),
        (-6600, -9900, None, 240), (-5800, -9900, None, 270),
        (-6000, -9100, None, 180), (-3600, -10400, 64.0, 225),
        # Dublon Town & Harbor Seawall
        (400, -5200, None, 270), (1400, -5200, None, 270),
        (2400, -5200, None, 270), (3400, -5000, None, 225),
        (5000, -5300, None, 225), (5400, -5300, None, 315),
        # Civil Hospital, Truk Shrine & Nenengua AA Battery
        (6000, -1800, None, 225), (9000, -2800, None, 180),
        (14900, -1600, None, 225), (15600, -1700, None, 270),
        (16100, -1200, None, 0), (15300, -600, None, 135),
        # Comms Ridge, 100m Tunnel Portals & Kuchua Causeway
        (-1200, 600, None, 270), (-800, 600, None, 270),
        (-3450, 968, z_t1, 0), (-6150, 2832, z_t1, 180),
        (-1600, 2600, 80.0, 270), (-1600, 4800, 80.0, 270),
        (-1600, 6800, 80.0, 270), (-1600, 9000, 80.0, 270),
        # Roro HQ & West Submarine Cove
        (-11600, 5400, None, 270), (-12400, 5600, None, 0),
        (-17600, 4200, 64.0, 180),
        # 4th Fleet Gatehouse, HQ 2nd-floor balcony, Citadel & Naval Hospital verandas
        (-1720, 10360, None, 270), (-1480, 10360, None, 270),
        (-2360, 13410, z_hq_actual + 144.0, 270), (-1640, 13410, z_hq_actual + 144.0, 270),
        (-4200, 17000, None, 270), (-4800, 17000, None, 270),
        (9800, 14600, None, 270), (11200, 14600, None, 270),
        (15200, 17800, z_pb + 16.0, 45),
    ]
    for mx, my, floor_z, ma in mg_sites:
        fz = floor_z if floor_z is not None else ground_z(mx, my, 64.0)
        entities.append(
            entity_block(
                {
                    "classname": "misc_mg42",
                    "origin": f"{fmt(mx)} {fmt(my)} {fmt(fz + 24.0)}",
                    "angle": fmt(ma),
                    "harc": "60",
                    "varc": "45",
                }
            )
        )

    # 20 Health + Ammo Cabinet Pairs (40 entities — grounded directly to floor/terrain!)
    cabinet_pairs: list[tuple[float, float, float | None]] = [
        (-9400, -14100, z_cav), (-9000, -14100, z_cav),  # Allies Cavern HQ
        (-11400, -16200, None), (-6400, -9400, None),
        (-3600, -10400, 64.0), (1200, -4700, None),
        (2800, -4700, None), (6200, -1400, None),
        (9200, -2600, None), (15600, -1200, None),
        (-1000, 1000, None), (-4800, 1840, z_t1),
        (-1600, 10560, None), (-11800, 5600, None),
        (-17600, 4000, None), (-2000, 13000, None),
        (-4400, 17200, None), (-4000, 17200, None),
        (10400, 15200, None), (13000, 16600, None),
    ]
    for cx, cy, floor_z in cabinet_pairs:
        cz_h = floor_z if floor_z is not None else ground_z(cx - 32, cy, 64.0)
        cz_a = floor_z if floor_z is not None else ground_z(cx + 32, cy, 64.0)
        entities.append(entity_block({"classname": "misc_cabinet_health", "origin": f"{fmt(cx - 32)} {fmt(cy)} {fmt(cz_h)}", "angle": "0"}))
        entities.append(entity_block({"classname": "misc_cabinet_supply", "origin": f"{fmt(cx + 32)} {fmt(cy)} {fmt(cz_a)}", "angle": "0"}))

    # Tactical Location Callouts
    locations = [
        ("Nukan Seaplane Base", -8800, -16200, z_apron + 64),
        ("Aircraft Storage Cavern", -9200, -13920, z_cav + 64),
        ("10,000-Ton Oil Tank Farm", -6400, -9600, z_oil + 64),
        ("Main Fuel Dock", -3600, -11000, 128),
        ("Dublon Town Square", 1400, -4800, z_town + 64),
        ("Dublon Harbor Seawall", 5200, -5400, 128),
        ("1928 Chuuk Civil Hospital", 6200, -1600, z_civil + 64),
        ("Truk Shinto Shrine", 9200, -2800, z_shrine + 64),
        ("Nenengua 12.7cm AA Battery", 15600, -1200, z_aa + 64),
        ("Comms Ridge Courtyard", -1000, 800, 320),
        ("100m Flooded Comms Tunnel", -4800, 1900, z_t1 + 64),
        ("Kuchua Stone Causeway", -1600, 5800, 144),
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

    return "\n".join(entities) + "\n"


def main() -> None:
    OUT_MAP.parent.mkdir(parents=True, exist_ok=True)
    text = build_map()
    OUT_MAP.write_text(text)
    print(f"Wrote {OUT_MAP} ({len(text):,} bytes, {text.count('\"classname\"')} entities)")


if __name__ == "__main__":
    main()
