#!/usr/bin/env python3
"""Dublon Island WWII Pacific building & tunnel interior furniture/dressing props (LOD0 + LOD1 `.glb`).

Builds into src/models/dublonisland/props/<name>.glb (+ _lod1.glb) and writes
props/interiors/<name>/prop.toml. Uses stock W:ET VFS textures via bkit.BB so every piece gets
clean UVs, zero Z-fighting, and tight convex `col_*` collision hulls.

Props built (14):
  ijn_map_table           96 x 56 x 34 u naval tactical chart table with raised edge & brass compass
  tunnel_switchboard_desk 84 x 36 x 58 u military radio/telegraph switchboard desk & stool
  officer_desk_set        64 x 36 x 32 u colonial timber officer desk with drawer stack & chair
  filing_cabinet_steel    24 x 26 x 52 u 4-drawer military olive-steel filing cabinet
  hospital_iron_bed       72 x 34 x 36 u wrought-iron naval hospital cot with mattress & folded blanket
  medical_screen          64 x 14 x 64 u 3-panel folding canvas & wood ward privacy screen
  medicine_cabinet        42 x 18 x 68 u whitewashed hospital apothecary cabinet with shelves
  jp_shop_counter         96 x 32 x 36 u Natsushima wooden shopkeeper counter with display lip
  wooden_shelving_goods   72 x 20 x 76 u 4-tier timber supply shelf stocked with tins & crates
  burlap_sack_stack       56 x 42 x 30 u stacked rice/ration sacks on timber dunnage pallet
  school_desk_row         88 x 32 x 30 u combined 2-seat wooden classroom bench & writing desk
  church_pew_bench       112 x 26 x 36 u dark-timber nave pew bench with end standards & kneeler
  church_altar_table      84 x 36 x 46 u stepped whitewashed & timber church altar with lectern
  workshop_bench          96 x 34 x 44 u bolted aircraft/ordnance workbench with vise & tool rack
  bunker_bunk_bed         72 x 34 x 66 u two-tier steel garrison bunk bed with mattresses
  shrine_stone_lantern    28 x 28 x 72 u carved volcanic basalt toro shrine stone lantern

Usage:
  blender -b --python maps/dublonisland/props/interiors/build_interiors.py -- [names...] [--no-preview]
"""

from __future__ import annotations

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE.parent / "buildings"))
import dublon_kit as K  # noqa: E402
from bkit import (  # noqa: E402
    BB,
    T_CONC,
    T_DARK,
    T_FLOOR,
    T_LOUVER,
    T_RUST,
    T_SIDING,
    T_STEEL,
    T_STONE,
    T_STUCCO,
    T_STUCCO_CREAM,
    T_TIMBER,
)
from dublon_kit import prop_lib  # noqa: E402

OUT_DIR = K.MAP_DIR / "src" / "models" / "dublonisland" / "props"


def build_ijn_map_table(b: BB):
    # Heavy naval plotting table (96 x 56 x 34) with perimeter chart lip & recessed cream chart sheet
    b.box(T_TIMBER, (-48, -28, 28), (48, 28, 32), col="wood")
    b.box(T_STUCCO_CREAM, (-42, -22, 32), (42, 22, 33.2), col=None)  # nautical Truk chart sheet
    for sx in (-1, 1):
        b.box(T_LOUVER, (sx * 45 - 3, -28, 32), (sx * 45 + 3, 28, 34.5), col=None, lod="lod0")
    for sy in (-1, 1):
        b.box(T_LOUVER, (-42, sy * 25 - 3, 32), (42, sy * 25 + 3, 34.5), col=None, lod="lod0")
    # 4 corner legs + H-stretcher braces
    for sx in (-1, 1):
        for sy in (-1, 1):
            b.box(T_TIMBER, (sx * 40 - 3, sy * 21 - 3, 0), (sx * 40 + 3, sy * 21 + 3, 28), col=None)
    b.box(T_TIMBER, (-37, -23, 8), (37, -19, 12), col=None, lod="lod0")
    b.box(T_TIMBER, (-37, 19, 8), (37, 23, 12), col=None, lod="lod0")
    b.box(T_TIMBER, (-42, -19, 8), (-38, 19, 12), col=None, lod="lod0")
    b.box(T_TIMBER, (38, -19, 8), (42, 19, 12), col=None, lod="lod0")
    # Map weights & tactical markers
    b.box(T_DARK, (-22, -8, 33.2), (-14, -2, 35.5), col=None, lod="lod0")
    b.box(T_RUST, (12, 4, 33.2), (24, 10, 35.0), col=None, lod="lod0")
    b.items.append((None, "colbox", ((-46, -26, 0), (46, 26, 28)), "wood", True, "both"))


def build_tunnel_switchboard_desk(b: BB):
    # Steel & wood radio/telegraph switchboard desk (84 x 36 x 58)
    b.box(T_TIMBER, (-42, -18, 26), (42, 18, 30), col="wood")
    b.box(T_STEEL, (-40, -16, 0), (-24, 16, 26), col="metal")
    b.box(T_STEEL, (24, -16, 0), (40, 16, 26), col="metal")
    # Vertical radio / switchboard rack along +Y back edge
    b.box(T_DARK, (-38, 4, 30), (38, 17, 58), col="metal")
    # Instrument faceplates, dial knobs & handset cradle
    b.box(T_STEEL, (-34, 2.5, 34), (-6, 4, 54), col=None, lod="lod0")
    b.box(T_STEEL, (4, 2.5, 34), (34, 4, 54), col=None, lod="lod0")
    for kx in (-26, -16, 12, 24):
        b.cyl(T_RUST, (kx, 1.5, 42), (kx, 2.5, 42), 2.2, seg=8, col=None, lod="lod0")
    # Operator wooden stool tucked in front (-Y)
    b.box(T_TIMBER, (-10, -28, 16), (10, -14, 19), col="wood", lod="lod0")
    for sx in (-7, 7):
        for sy in (-26, -16):
            b.box(T_TIMBER, (sx - 1.5, sy - 1.5, 0), (sx + 1.5, sy + 1.5, 16), col=None, lod="lod0")


def build_officer_desk_set(b: BB):
    # Officer writing desk (64 x 36 x 30) + drawer pedestal + wooden chair
    b.box(T_TIMBER, (-32, -18, 27), (32, 18, 30), col="wood")
    b.box(T_SIDING, (10, -15, 0), (30, 15, 27), col="wood")  # right drawer pedestal
    for dz in (6, 14, 21):
        b.box(T_DARK, (17, -16.5, dz), (23, -15, dz + 2), col=None, lod="lod0")
    b.box(T_TIMBER, (-30, -16, 0), (-26, -12, 27), col=None)
    b.box(T_TIMBER, (-30, 12, 0), (-26, 16, 27), col=None)
    b.box(T_SIDING, (-26, 12, 6), (10, 15, 27), col=None)  # modesty panel
    # Desk blotter & brass lamp
    b.box(T_STUCCO_CREAM, (-16, -10, 30), (6, 6, 31), col=None, lod="lod0")
    b.cyl(T_RUST, (-22, 8, 30), (-22, 8, 40), 2.5, seg=8, col=None, lod="lod0")
    b.cyl(T_DARK, (-22, 8, 40), (-22, 8, 44), 6.0, 2.5, seg=10, col=None, lod="lod0")
    # Wooden chair pulled out on -Y side
    b.box(T_TIMBER, (-16, -34, 16), (0, -20, 18.5), col="wood", lod="lod0")
    b.box(T_TIMBER, (-16, -35, 18.5), (0, -32.5, 34), col="wood", lod="lod0")
    for sx in (-14, -2):
        for sy in (-33, -22):
            b.box(T_TIMBER, (sx - 1.5, sy - 1.5, 0), (sx + 1.5, sy + 1.5, 16), col=None, lod="lod0")
    b.items.append((None, "colbox", ((-30, -16, 0), (10, 16, 27)), "wood", True, "both"))


def build_filing_cabinet_steel(b: BB):
    # 4-drawer military olive/grey steel filing cabinet (24 x 26 x 52)
    b.box(T_STEEL, (-12, -13, 0), (12, 13, 52), col="metal")
    for k in range(4):
        z0 = 2 + k * 12.2
        b.box(T_DARK, (-10, -14.2, z0 + 1), (10, -13, z0 + 10.5), col=None, lod="lod0")
        b.box(T_RUST, (-3.5, -15.4, z0 + 5), (3.5, -14.2, z0 + 7), col=None, lod="lod0")


def build_hospital_iron_bed(b: BB):
    # Wrought-iron WWII naval hospital cot (72 x 34 x 36)
    # 4 vertical bedposts (headboard higher at -X, footboard at +X)
    for sy in (-15, 15):
        b.box(T_DARK, (-35, sy - 1.5, 0), (-32, sy + 1.5, 36), col=None)
        b.box(T_DARK, (32, sy - 1.5, 0), (35, sy + 1.5, 28), col=None)
    # Headboard & footboard crossbars
    b.box(T_DARK, (-35, -15, 33), (-32, 15, 36), col="metal")
    b.box(T_DARK, (-35, -15, 22), (-32, 15, 24.5), col=None, lod="lod0")
    b.box(T_DARK, (32, -15, 25), (35, 15, 28), col="metal")
    # Frame rails
    b.box(T_DARK, (-34, -16, 13), (34, 16, 16), col="metal")
    # White canvas mattress + pillow + folded olive blanket at foot
    b.box(T_STUCCO, (-31.5, -14.5, 16), (31.5, 14.5, 22), col="wood")
    b.box(T_STUCCO_CREAM, (-29, -11, 22), (-17, 11, 25.5), col=None, lod="lod0")
    b.box(T_LOUVER, (12, -14.5, 22), (30, 14.5, 24.5), col=None, lod="lod0")
    b.items.append((None, "colbox", ((-35, -16, 0), (35, 16, 22)), "metal", True, "both"))


def build_medical_screen(b: BB):
    # 3-panel folding canvas & wood ward privacy screen (64 x 14 x 64)
    # Center panel straight, side wings angled slightly forward via stepped boxes
    b.box(T_TIMBER, (-12, -1.5, 4), (12, 1.5, 64), col="wood")
    b.box(T_STUCCO, (-10, -2.5, 8), (10, 2.5, 60), col=None)
    for sx in (-1, 1):
        b.box(T_TIMBER, (sx * 12, -6, 4), (sx * 32, -3, 64), col="wood")
        b.box(T_STUCCO, (sx * 14, -7, 8), (sx * 30, -2, 60), col=None)
        b.box(T_TIMBER, (sx * 28, -9, 0), (sx * 31, 0, 4), col=None)
    b.box(T_TIMBER, (-11, -5, 0), (-8, 5, 4), col=None)
    b.box(T_TIMBER, (8, -5, 0), (11, 5, 4), col=None)


def build_medicine_cabinet(b: BB):
    # Whitewashed hospital apothecary cabinet (42 x 18 x 68)
    b.box(T_STUCCO, (-21, -9, 0), (21, 9, 28), col="wood")  # lower closed cupboard
    b.box(T_STUCCO_CREAM, (-20, -10.2, 2), (-1, -9, 26), col=None, lod="lod0")
    b.box(T_STUCCO_CREAM, (1, -10.2, 2), (20, -9, 26), col=None, lod="lod0")
    # Upper open-shelf medical rack
    b.box(T_STUCCO, (-21, 5, 28), (21, 9, 68), col="wood")
    for sx in (-1, 1):
        b.box(T_STUCCO, (sx * 19.5 - 1.5, -8, 28), (sx * 19.5 + 1.5, 5, 68), col="wood")
    b.box(T_STUCCO, (-21, -9, 65), (21, 9, 68), col="wood")
    for sz in (38, 48, 57):
        b.box(T_TIMBER, (-18, -7, sz), (18, 5, sz + 2), col=None, lod="lod0")
        for bx in (-12, -4, 5, 12):
            b.cyl(T_DARK if bx < 0 else T_RUST, (bx, -1, sz + 2), (bx, -1, sz + 7), 1.8, seg=6, col=None, lod="lod0")


def build_jp_shop_counter(b: BB):
    # Natsushima wooden shop counter (96 x 32 x 36)
    b.box(T_SIDING, (-46, -14, 0), (46, 14, 33), col="wood")
    b.box(T_TIMBER, (-48, -16, 33), (48, 16, 36), col="wood")
    # Front timber stiles & recessed panels
    for sx in (-44, -15, 15, 44):
        b.box(T_LOUVER, (sx - 2, -15.5, 2), (sx + 2, -14, 33), col=None, lod="lod0")
    # Countertop wooden cash box & scales
    b.box(T_DARK, (20, -6, 36), (34, 6, 43), col=None, lod="lod0")
    b.box(T_STUCCO_CREAM, (-28, -8, 36), (-12, 8, 41), col=None, lod="lod0")


def build_wooden_shelving_goods(b: BB):
    # 4-tier timber warehouse/shop shelving unit (72 x 20 x 76) stocked with crates & tins
    for sx in (-34, 0, 34):
        for sy in (-8, 8):
            b.box(T_TIMBER, (sx - 1.8, sy - 1.8, 0), (sx + 1.8, sy + 1.8, 76), col=None)
    for sz in (10, 30, 50, 70):
        b.box(T_FLOOR, (-36, -10, sz), (36, 10, sz + 2.5), col="wood")
    # Goods crates & supply tins on shelves
    b.box(T_SIDING, (-30, -7, 12.5), (-8, 7, 25), col=None, lod="lod0")
    b.box(T_LOUVER, (8, -7, 12.5), (30, 7, 26), col=None, lod="lod0")
    b.box(T_STUCCO_CREAM, (-28, -6, 32.5), (-12, 6, 44), col=None, lod="lod0")
    b.box(T_RUST, (6, -6, 32.5), (26, 6, 43), col=None, lod="lod0")
    b.box(T_SIDING, (-26, -7, 52.5), (-4, 7, 64), col=None, lod="lod0")
    for tx in (10, 18, 26):
        b.cyl(T_STEEL, (tx, 0, 52.5), (tx, 0, 62), 3.0, seg=8, col=None, lod="lod0")
    b.items.append((None, "colbox", ((-36, -10, 0), (36, 10, 76)), "wood", True, "both"))


def build_burlap_sack_stack(b: BB):
    # Stacked rice/ration sacks on low timber pallet (56 x 42 x 30)
    b.box(T_TIMBER, (-28, -21, 0), (28, 21, 5), col="wood")
    # Bottom layer: 4 plump sacks
    for sx in (-13, 13):
        for sy in (-10, 10):
            b.box(T_STUCCO_CREAM, (sx - 11.5, sy - 8.5, 5), (sx + 11.5, sy + 8.5, 15.5), col="wood", bevel=2.5)
    # Upper layer: 2 cross-stacked sacks
    b.box(T_STUCCO_CREAM, (-20, -10, 15.5), (0, 10, 26), col="wood", bevel=2.5)
    b.box(T_STUCCO_CREAM, (2, -11, 15.5), (22, 9, 26.5), col="wood", bevel=2.5)


def build_school_desk_row(b: BB):
    # Combined 2-seat colonial wooden classroom bench & desk (88 x 32 x 30)
    b.box(T_TIMBER, (-44, 0, 26), (44, 16, 29), col="wood")          # desk top
    b.box(T_SIDING, (-42, 2, 19), (42, 15, 26), col=None, lod="lod0")  # book cubby box
    b.box(T_TIMBER, (-44, -16, 15), (44, -5, 17.5), col="wood")      # bench seat
    b.box(T_TIMBER, (-44, -17, 17.5), (44, -14.5, 29), col="wood")   # bench backrest
    for sx in (-40, 0, 40):
        b.box(T_DARK, (sx - 2, -15, 0), (sx + 2, 14, 4), col=None)
        b.box(T_DARK, (sx - 1.8, 6, 4), (sx + 1.8, 10, 26), col=None)
        b.box(T_DARK, (sx - 1.8, -12, 4), (sx + 1.8, -8, 15), col=None)
    b.items.append((None, "colbox", ((-44, -17, 0), (44, 16, 29)), "wood", True, "both"))


def build_church_pew_bench(b: BB):
    # Long dark-timber church nave pew (112 x 26 x 36)
    b.box(T_LOUVER, (-56, -10, 16), (56, 4, 19), col="wood")         # seat plank
    b.box(T_LOUVER, (-56, 3, 19), (56, 6.5, 36), col="wood")         # backrest
    b.box(T_TIMBER, (-54, -12, 4), (54, -7, 6.5), col=None, lod="lod0")  # kneeler bar
    for sx in (-54, 0, 54):
        b.box(T_TIMBER, (sx - 2.5, -12, 0), (sx + 2.5, 8, 36), col="wood")


def build_church_altar_table(b: BB):
    # Stepped whitewashed & timber church altar (84 x 36 x 46)
    b.box(T_STONE, (-46, -22, 0), (46, 22, 6), col="")
    b.box(T_STUCCO, (-38, -16, 6), (38, 16, 38), col="wood")
    b.box(T_TIMBER, (-42, -18, 38), (42, 18, 41), col="wood")
    b.box(T_STUCCO_CREAM, (-36, -18.8, 32), (36, 18.8, 41.6), col=None, lod="lod0")  # altar cloth
    # Brass candlesticks & cross stand
    for sx in (-28, 28):
        b.cyl(T_RUST, (sx, 6, 41.6), (sx, 6, 52), 1.8, seg=8, col=None, lod="lod0")
    b.box(T_TIMBER, (-2, 8, 41.6), (2, 12, 62), col=None, lod="lod0")
    b.box(T_TIMBER, (-8, 8, 53), (8, 12, 56), col=None, lod="lod0")


def build_workshop_bench(b: BB):
    # Heavy bolted timber & iron hangar/warehouse workbench (96 x 34 x 44)
    b.box(T_TIMBER, (-48, -17, 30), (48, 17, 34), col="wood")
    b.box(T_FLOOR, (-44, -14, 9), (44, 14, 12), col="wood")  # lower tool shelf
    for sx in (-44, 0, 44):
        for sy in (-14, 14):
            b.box(T_DARK, (sx - 2.5, sy - 2.5, 0), (sx + 2.5, sy + 2.5, 30), col=None)
    # Tool backboard & bench vise
    b.box(T_SIDING, (-46, 14, 34), (46, 17, 54), col="wood", lod="lod0")
    b.box(T_DARK, (30, -16, 34), (42, -6, 42), col="metal", lod="lod0")  # vise
    b.box(T_RUST, (-34, -8, 34), (-14, 6, 42), col=None, lod="lod0")     # steel toolbox
    b.items.append((None, "colbox", ((-48, -17, 0), (48, 17, 34)), "wood", True, "both"))


def build_bunker_bunk_bed(b: BB):
    # Two-tier tubular steel garrison bunk bed (72 x 34 x 66)
    for sx in (-35, 35):
        for sy in (-16, 16):
            b.box(T_DARK, (sx - 1.6, sy - 1.6, 0), (sx + 1.6, sy + 1.6, 66), col=None)
    for z in (14, 46):
        b.box(T_DARK, (-35, -16, z), (35, 16, z + 3), col="metal")
        b.box(T_LOUVER, (-32.5, -14, z + 3), (32.5, 14, z + 8), col="wood")
        b.box(T_STUCCO_CREAM, (-30, -10, z + 8), (-20, 10, z + 11), col=None, lod="lod0")
    # End ladder rungs at +X
    for rz in (18, 28, 38, 48):
        b.box(T_DARK, (33.5, -6, rz), (36.5, 6, rz + 2), col=None, lod="lod0")
    b.items.append((None, "colbox", ((-36, -17, 0), (36, 17, 66)), "metal", True, "both"))


def build_shrine_stone_lantern(b: BB):
    # Traditional carved volcanic basalt toro stone lantern (28 x 28 x 72)
    b.box(T_STONE, (-14, -14, 0), (14, 14, 10), col="")             # base plinth
    b.cyl(T_STONE, (0, 0, 10), (0, 0, 40), 7.0, 5.5, seg=8, col="")  # shaft
    b.box(T_STONE, (-12, -12, 40), (12, 12, 46), col="")            # middle platform
    # Firebox chamber (4 corner pillars + warm paper core)
    for sx in (-8, 8):
        for sy in (-8, 8):
            b.box(T_STONE, (sx - 2, sy - 2, 46), (sx + 2, sy + 2, 58), col=None)
    b.box(T_STUCCO_CREAM, (-6, -6, 47), (6, 6, 57), col=None, lod="lod0")
    b.items.append((None, "colbox", ((-10, -10, 46), (10, 10, 58)), "", True, "both"))
    # Stepped pyramidal stone cap + finial
    b.box(T_STONE, (-15, -15, 58), (15, 15, 63), col="")
    b.box(T_STONE, (-10, -10, 63), (10, 10, 67), col="")
    b.cyl(T_STONE, (0, 0, 67), (0, 0, 72), 3.5, 1.0, seg=8, col=None, lod="lod0")


PROPS = {
    "ijn_map_table": (build_ijn_map_table, (96, 56, 35), "Naval tactical plotting map table"),
    "tunnel_switchboard_desk": (build_tunnel_switchboard_desk, (84, 46, 58), "Military radio & telegraph switchboard desk"),
    "officer_desk_set": (build_officer_desk_set, (64, 54, 44), "Colonial timber officer writing desk & chair"),
    "filing_cabinet_steel": (build_filing_cabinet_steel, (24, 28, 52), "4-drawer steel military filing cabinet"),
    "hospital_iron_bed": (build_hospital_iron_bed, (72, 34, 36), "Wrought-iron naval hospital cot with mattress"),
    "medical_screen": (build_medical_screen, (64, 14, 64), "3-panel folding canvas ward privacy screen"),
    "medicine_cabinet": (build_medicine_cabinet, (42, 18, 68), "Whitewashed hospital medicine & apothecary cabinet"),
    "jp_shop_counter": (build_jp_shop_counter, (96, 32, 43), "Natsushima wooden shopkeeper counter"),
    "wooden_shelving_goods": (build_wooden_shelving_goods, (72, 20, 76), "4-tier wooden supply & merchandise shelf"),
    "burlap_sack_stack": (build_burlap_sack_stack, (56, 42, 27), "Stacked burlap rice & ration sacks on pallet"),
    "school_desk_row": (build_school_desk_row, (88, 33, 29), "Combined 2-seat wooden classroom bench & desk"),
    "church_pew_bench": (build_church_pew_bench, (112, 26, 36), "Dark-timber church nave pew bench"),
    "church_altar_table": (build_church_altar_table, (92, 44, 62), "Stepped whitewashed & timber church altar"),
    "workshop_bench": (build_workshop_bench, (96, 34, 54), "Heavy hangar/warehouse workbench with vise"),
    "bunker_bunk_bed": (build_bunker_bunk_bed, (72, 34, 66), "Two-tier tubular steel bunker bunk bed"),
    "shrine_stone_lantern": (build_shrine_stone_lantern, (30, 30, 72), "Carved basalt Shinto toro stone lantern"),
}

PROP_TOML = """# ETGold prop manifest for Dublon Island: {name}

[prop]
name = "{name}"
author = "ETGold"
license = "GPL-3.0-or-later"
category = "interior_furniture"
has_collision = true
has_lod1 = true
wind_sway = false
dimensions_et = [{dx:.1f}, {dy:.1f}, {dz:.1f}]
forward_axis = "+X"
description = "{desc}"

[[material]]
slot = "stock_vfs"
source = "vfs"
vfs_path = "textures/wood/wood_m13"
"""


def main() -> None:
    flags = K.argv_flags()
    names = [n for n in flags if not n.startswith("--")] or list(PROPS)
    for name in names:
        fn, dims, desc = PROPS[name]
        pdir = HERE / name
        pdir.mkdir(parents=True, exist_ok=True)
        (pdir / "prop.toml").write_text(PROP_TOML.format(
            name=name, dx=dims[0], dy=dims[1], dz=dims[2], desc=desc))
        for lod1 in (False, True):
            prop_lib.reset_scene()
            b = BB(lod1)
            fn(b)
            b.emit(collide=not lod1)
            print(f"[{name}] {'LOD1' if lod1 else 'LOD0'} triangles: {K.tri_count()}")
            if not lod1 and "--no-preview" not in flags:
                K.render_preview(pdir / "preview.png", samples=10)
            out = OUT_DIR / (f"{name}_lod1.glb" if lod1 else f"{name}.glb")
            K.export_prop_glb(out, include_collision=not lod1)


if __name__ == "__main__":
    main()
