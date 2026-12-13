#!/usr/bin/env python3
"""Dublon Island set dressing: lived-in buildings, roadside works, shore life and ambience.

Called by build_greybox_map.py after every gameplay entity exists, so each placement can be
checked against what is already in the map. Props come from props/dressing/build_dressing.py
plus a few pieces of the older kits.

Rules every ground placement obeys (a placement that breaks one is skipped and reported):
  * grounded on the heightfield over its own footprint, and only where the drop across that
    footprint is covered by the prop's buried skirt;
  * dry land only (no footprint point below z = 12);
  * no footprint point on a road (ROAD_HALF_WIDTH + 4) or an authored footpath;
  * clear of spawn points, vehicle pads, MG nests, cabinets, flags and objectives;
  * clear of every brush (berms, fences, walls, wharves, casings) at ground level;
  * clear of existing props, building plots and other dressing.

Nothing here adds or moves a weapon, spawn or objective. Roadside cover is symmetric: it
sits beside the roads both teams use, and no emplacement is armed.
"""

from __future__ import annotations

import math
import re

import generate_terrain as terrain
from dressing_plots import GRASS_CLEAR

PROP = "models/dublonisland/props/{}.glb"

# name: (half_x, half_y, buried skirt). Skirt 0 = legs and wheels, wants level ground.
FOOT = {
    "jp_rain_cistern": (40, 40, 12), "utility_pole": (7, 7, 16), "handcart_rearcar": (62, 30, 0),
    "fish_drying_rack": (22, 66, 0), "copra_drying_tray": (60, 30, 0), "sake_barrel_stack": (22, 46, 0),
    "ceramic_jar_cluster": (35, 35, 0), "market_stall": (45, 62, 0), "air_raid_dugout": (140, 104, 24),
    "school_hoanden": (56, 44, 16), "memorial_stele": (24, 36, 16), "shrine_offering_box": (18, 33, 0),
    "stone_wall_basalt": (128, 17, 28), "stone_wall_basalt_short": (64, 17, 48), "sandbag_wall": (76, 17, 10), "sandbag_ring_half": (103, 103, 14),
    "coconut_log_bunker": (82, 84, 16), "log_barricade": (16, 84, 12), "palm_log_pile": (86, 60, 6),
    "aa_gun_25mm_twin": (34, 34, 8), "truck_wreck_burnt": (118, 44, 0), "sentry_box": (30, 30, 10),
    "checkpoint_barrier": (14, 14, 10), "fuel_drum_cluster": (58, 30, 0), "torpedo_trolley": (104, 20, 0),
    "seaplane_float_dolly": (118, 26, 0), "searchlight_150cm": (46, 46, 12),
    "octagonal_water_tank": (90, 95, 24), "fuel_pipeline_run": (128, 20, 16),
    "barge_wreck_daihatsu": (240, 54, 14), "outrigger_canoe": (140, 60, 0),
    "chuuk_thatch_hut": (112, 98, 28), "chuuk_meeting_house": (222, 140, 28),
    "burned_shop_ruin": (160, 136, 32), "stretcher_trestle": (46, 13, 0), "cookhouse_kamado": (62, 28, 0),
    "shop_kanban": (9, 12, 0), "sign_board": (4, 52, 12),
    "shrine_stone_lantern": (15, 15, 0), "supply_crate": (30, 30, 0), "burlap_sack_stack": (28, 21, 0),
}
# Maximum ground variation under legged props. Low frames need a flatter site.
SLOPE_SLACK = {"truck_wreck_burnt": 22.0, "outrigger_canoe": 24.0, "handcart_rearcar": 16.0,
               "fuel_drum_cluster": 4.0, "fish_drying_rack": 4.0}
# Origin relative to the highest ground sample, accounting for thresholds and buried skirts.
SKIRT_OFFSETS = {"school_hoanden": 3.0, "air_raid_dugout": 1.0, "sandbag_ring_half": -4.0,
                 "chuuk_meeting_house": 2.0}
# Enterable or floor-bearing pieces: must stand on grass-free ground (dressing_plots.GRASS_CLEAR).
FLOORED = {"chuuk_thatch_hut", "chuuk_meeting_house", "air_raid_dugout", "coconut_log_bunker",
           "burned_shop_ruin"}
BIG = FLOORED | {"octagonal_water_tank", "barge_wreck_daihatsu", "truck_wreck_burnt"}

KEEP_CLEAR = {
    "team_CTF_bluespawn": 170.0, "team_CTF_redspawn": 170.0, "info_player_deathmatch": 170.0,
    "vehicle_spawn": 280.0, "misc_mg42": 140.0, "misc_cabinet_health": 110.0, "misc_cabinet_supply": 110.0,
    "egw_objective": 300.0, "egw_capture_flag": 200.0, "egw_carryable": 100.0, "egw_dropoff_zone": 200.0,
}

# --------------------------------------------------------------------------------------------
# Building interiors (building-local coordinates, see props/buildings/build_buildings.py)
# --------------------------------------------------------------------------------------------
# Street frontage for the town.SHOPS uses; the rooms themselves are laid out in
# build_greybox_map.shop_rooms. Only trades with a matching kanban get a pavement sign.
_SHOP_KANBAN = {"grocer": "general_store", "post": "post_office", "cove": "canteen"}


def shop_frontage(use: str):
    """[(floor offset, items)] for one shop house: a noren in the storefront and a sign."""
    out = [(16.0, [("shop_noren", -16, -82, 270)])]
    if use in _SHOP_KANBAN:
        out.append((6.0, [(f"shop_kanban_{_SHOP_KANBAN[use]}", 124, -110, 0)]))
    return out


# Extra pieces for the three ijn_seaplane_hq blocks, by site.
HQ_BLOCK_EXTRA = {
    "seaplane": [("rifle_rack", -132, -60, 180), ("radio_set_table", -238, 97, 90)],
    "comms": [("radio_set_table", -238, 97, 90), ("hinomaru_wall_flag", 37.5, -46, 180)],
    "citadel": [("rifle_rack", -132, -60, 180), ("radio_set_table", -238, 97, 90),
                ("hinomaru_wall_flag", 37.5, -46, 180)],
}
FLEET_HQ_G_EXTRA = [("rifle_rack", 300, -102, 180), ("hinomaru_wall_flag", 144.5, 60, 180)]
FLEET_HQ_F2_EXTRA = [("wall_map_board", 130, -102, 180), ("hinomaru_wall_flag", -195.5, 40, 0)]
# Seaplane hangar: ordnance handling instead of the generic stores layout.
HANGAR_INT = [
    ("workshop_bench", -320, 122, 180),
    ("wooden_shelving_goods", -40, 128, 180),
    ("wooden_shelving_goods", 110, 128, 180),
    ("torpedo_trolley", -125, -130, 0),
    ("fuel_drum_cluster", 252, -120, 0),
]

# --------------------------------------------------------------------------------------------
# Roadside points of interest. Cluster-local frame: +X points at the road, origin `r` units
# from the centreline, so the road edge is the line x = r - 120.
# --------------------------------------------------------------------------------------------
def _checkpoint(sign="keep_out", **_):
    return 215, [("sentry_box", 0, 0, 0), ("checkpoint_barrier", 72, 110, -90), ("sandbag_wall", 90, -48, 90),
                 ("sandbag_wall", -10, 150, 0), (f"sign_board_{sign}", 34, -150, 90), ("utility_pole", 52, 235, 0),
                 ("fuel_drum_cluster", -75, -115, 20)]


def _bunker_post(face=0, **_):
    return 265, [("coconut_log_bunker", 0, 0, face), ("sandbag_wall", 118, 165, 90), ("log_barricade", 120, -175, 0),
                 ("palm_log_pile", -70, 200, 90), ("fuel_drum_cluster", -120, -70, 40)]


def _wreck(**_):
    return 195, [("truck_wreck_burnt", 0, 0, 82), ("fuel_drum_cluster", -75, 160, 35),
                 ("handcart_rearcar", -70, -175, 200)]


def _supply_dump(**_):
    return 290, [("palm_log_pile", 0, 0, 90), ("fuel_drum_cluster", 70, 140, 10), ("fuel_drum_cluster", -85, 130, 75),
                 ("burlap_sack_stack", 60, -130, 0), ("supply_crate", -36, -158, 20), ("sandbag_wall", 130, 10, 90),
                 ("handcart_rearcar", 152, -225, 90)]


def _hamlet(big=False, coastal=False, **_):
    jars = (-90, -350) if big else (-145, -40)
    items = [("chuuk_thatch_hut", 0, -150, 90), ("chuuk_thatch_hut", 20, 150, 90),
             ("copra_drying_tray", 165, 0, 90), ("ceramic_jar_cluster", *jars, 0),
             ("stone_wall_basalt", 205, -190, 90)]
    if big:
        items += [("chuuk_meeting_house", -330, 0, 90), ("stone_wall_basalt", 205, 190, 90)]
    if coastal:
        items.append(("fish_drying_rack", 76, -370, 0))
    return 350, items


def _aa_position(**_):
    return 300, [("aa_gun_25mm_twin", 0, 0, 0), ("sandbag_ring_half", 0, 0, 0, "nested"),
                 ("searchlight_150cm", -60, 240, 25), ("fuel_drum_cluster", -150, 110, 0),
                 ("sandbag_wall", -20, -215, 90), ("sign_board_keep_out", 118, -150, 90)]


def _barricade(**_):
    return 176, [("log_barricade", 0, -70, 0), ("sandbag_wall", 20, 140, 90)]


def _kerb(**_):
    """Cover on the graded shoulder itself, for cuttings with no level ground beside the road.
    Two short deep-skirted walls step with the gradient. They occupy 85..119 u from the
    centreline on one side only, so the lane stays > 200 u wide."""
    return 102, [("stone_wall_basalt_short", 0, -72, 90, "road"), ("stone_wall_basalt_short", 0, 72, 90, "road")]


def _memorial(**_):
    return 180, [("memorial_stele", 0, 0, 0), ("shrine_stone_lantern", 25, -75, 0),
                 ("shrine_stone_lantern", 25, 75, 0), ("stone_wall_basalt", -96, 0, 90)]


def _water_tank(**_):
    return 330, [("octagonal_water_tank", 0, 0, 90), ("stone_wall_basalt", -150, 0, 90)]


def _dugout(**_):
    return 340, [("air_raid_dugout", 0, 0, 0), ("sign_board_air_raid_shelter", 158, -140, 90),
                 ("sandbag_wall", 195, 120, 90)]


TEMPLATES = {"checkpoint": _checkpoint, "bunker_post": _bunker_post, "wreck": _wreck, "supply_dump": _supply_dump,
             "hamlet": _hamlet, "aa_position": _aa_position, "barricade": _barricade, "memorial": _memorial,
             "water_tank": _water_tank, "dugout": _dugout, "kerb": _kerb}

# (road, distance along it, side of travel, template, options). Spaced so a runner on any
# long road is rarely more than ~1200 u from hard cover.
ROAD_POIS = [
    # Seaplane base -> oil farm -> town
    ("south_ring", 1200, "R", "checkpoint", {"sign": "seaplane_base"}),
    ("south_ring", 4400, "R", "wreck", {}),
    ("south_ring", 5600, "R", "supply_dump", {}),
    ("south_ring", 7600, "L", "bunker_post", {"face": 25}),
    ("south_ring", 10800, "L", "checkpoint", {"sign": "oil_store"}),
    ("south_ring", 11300, "L", "wreck", {}),
    ("south_ring", 12400, "L", "barricade", {}),
    ("south_ring", 13200, "R", "memorial", {}),
    ("south_ring", 14000, "L", "barricade", {}),
    ("south_ring", 15500, "R", "hamlet", {"coastal": True}),
    ("south_ring", 16400, "L", "aa_position", {}),
    ("south_ring", 22800, "L", "barricade", {}),
    # Comms Ridge -> town
    ("comms_to_town", 800, "R", "aa_position", {}),
    ("comms_to_town", 1700, "R", "water_tank", {}),
    ("comms_to_town", 2300, "R", "wreck", {}),
    ("comms_to_town", 2900, "L", "barricade", {}),
    ("comms_to_town", 3300, "R", "memorial", {}),
    ("comms_to_town", 3800, "L", "barricade", {}),
    ("comms_to_town", 4400, "R", "checkpoint", {"sign": "town"}),
    # Bay south shore and the battery switchback
    ("bay_south_shore", 750, "R", "hamlet", {"coastal": True}),
    ("bay_south_shore", 1500, "L", "bunker_post", {"face": -25}),
    ("bay_south_shore", 2500, "L", "wreck", {}),
    ("bay_south_shore", 3200, "R", "barricade", {}),
    ("bay_south_shore", 4000, "L", "memorial", {}),
    ("bay_south_shore", 4700, "R", "kerb", {}),
    ("battery_north_switchback", 3500, "L", "aa_position", {}),
    ("battery_north_switchback", 5000, "L", "kerb", {}),
    ("battery_north_switchback", 6200, "R", "kerb", {}),
    ("battery_north_switchback", 7400, "L", "kerb", {}),
    ("battery_north_switchback", 8600, "R", "kerb", {}),
    ("battery_north_switchback", 10000, "L", "wreck", {}),
    ("battery_north_switchback", 11000, "L", "supply_dump", {}),
    ("battery_north_switchback", 11600, "L", "bunker_post", {"face": 20}),
    # Town -> civil hospital -> shrine -> Nenengua battery
    ("nenengua_climb", 1200, "R", "barricade", {}),
    ("nenengua_climb", 2000, "R", "wreck", {}),
    ("nenengua_climb", 2500, "L", "bunker_post", {"face": -20}),
    ("nenengua_climb", 4000, "R", "water_tank", {}),
    ("nenengua_climb", 5500, "R", "hamlet", {}),
    ("nenengua_climb", 6500, "R", "bunker_post", {"face": -20}),
    ("nenengua_climb", 8600, "L", "wreck", {}),
    ("nenengua_climb", 9600, "L", "kerb", {}),
    ("nenengua_climb", 11200, "L", "kerb", {}),
    ("nenengua_climb", 12400, "L", "kerb", {}),
    ("nenengua_climb", 13500, "R", "kerb", {}),
    ("nenengua_climb", 14300, "L", "kerb", {}),
    # 4th Fleet HQ -> naval hospital
    ("north_shore_east", 1800, "L", "checkpoint", {"sign": "fleet_hq"}),
    ("north_shore_east", 2400, "L", "supply_dump", {}),
    ("north_shore_east", 3600, "L", "wreck", {}),
    ("north_shore_east", 4800, "L", "bunker_post", {"face": 25}),
    ("north_shore_east", 6500, "L", "hamlet", {"big": True, "coastal": True}),
    ("north_shore_east", 7800, "L", "aa_position", {}),
    ("north_shore_east", 8500, "L", "wreck", {}),
    ("north_shore_east", 9600, "L", "barricade", {}),
    ("north_shore_east", 10800, "L", "checkpoint", {"sign": "naval_hospital"}),
    ("north_shore_east", 11700, "L", "memorial", {}),
    # Roro
    ("roro_coastal", 600, "L", "barricade", {}),
    ("roro_coastal", 1200, "L", "wreck", {}),
    ("roro_coastal", 1850, "L", "hamlet", {}),
    ("roro_coastal", 3000, "L", "barricade", {}),
    ("roro_coastal", 4200, "L", "bunker_post", {"face": -25}),
    ("roro_coastal", 5000, "R", "kerb", {}),
    ("roro_north", 1800, "L", "kerb", {}),
    ("roro_north", 3000, "R", "memorial", {}),
    ("roro_north", 4200, "L", "kerb", {}),
    ("roro_north", 5600, "R", "kerb", {}),
    ("roro_north", 7200, "L", "bunker_post", {"face": 25}),
    ("roro_north", 9000, "L", "supply_dump", {}),
    ("roro_north", 9600, "L", "wreck", {}),
    ("roro_north", 10400, "L", "hamlet", {"coastal": True}),
    ("roro_north", 11400, "L", "checkpoint", {"sign": "keep_out"}),
    ("roro_west_pass", 2400, "L", "kerb", {}),
    ("roro_west_pass", 3600, "R", "memorial", {}),
    ("roro_west_pass", 4800, "R", "barricade", {}),
    # West coast road
    ("west_coast", 1200, "L", "barricade", {}),
    ("west_coast", 3600, "L", "wreck", {}),
    ("west_coast", 4200, "R", "hamlet", {}),
    ("west_coast", 7200, "L", "memorial", {}),
    ("west_coast", 9000, "L", "barricade", {}),
    ("west_coast", 11000, "L", "kerb", {}),
    ("west_coast", 13000, "L", "memorial", {}),
    ("west_coast", 15600, "L", "bunker_post", {"face": 20}),
    ("west_coast", 16800, "L", "hamlet", {"big": True}),
    ("west_coast", 17400, "R", "aa_position", {}),
    ("west_coast", 18200, "R", "wreck", {}),
    ("west_coast", 21600, "L", "supply_dump", {}),
    # Citadel climb and the hospital depot spur
    ("citadel_road", 1800, "R", "wreck", {}),
    ("citadel_road", 2500, "L", "kerb", {}),
    ("citadel_road", 3300, "R", "barricade", {}),
    ("citadel_road", 4400, "L", "kerb", {}),
    ("citadel_road", 5500, "R", "kerb", {}),
    ("hospital_depot", 1800, "R", "dugout", {}),
    ("hospital_depot", 2400, "R", "supply_dump", {}),
    ("hospital_depot", 3000, "R", "wreck", {}),
    ("hospital_depot", 3600, "R", "barricade", {}),
]

# Single pieces strung along a road: (road, s0, s1, step, side, r, prop, yaw relative to "facing the road").
ROAD_RUNS = [
    ("south_ring", 16700, 22000, 520, "L", 150, "utility_pole", 0),
    ("comms_to_town", 4700, 5500, 400, "L", 150, "utility_pole", 0),
    ("hq_gatehouse", 300, 2200, 480, "R", 150, "utility_pole", 0),
    ("hospital_depot", 200, 1500, 430, "R", 150, "utility_pole", 0),
    ("north_shore_east", 12000, 12700, 350, "L", 150, "utility_pole", 0),
    ("fuel_dock_spur", 1430, 1700, 258, "R", 320, "fuel_pipeline_run", 90),
    ("south_ring", 16900, 16900, 1, "R", 182, "sign_board_town", 90),
    ("citadel_road", 6000, 6000, 1, "R", 182, "sign_board_keep_out", 90),
]

# World-space pieces around the named sites: (prop, x, y, yaw[, flags]).
SITE_DRESSING = [
    # --- Nukan seaplane apron: handling gear and cover across the open concrete ---
    ("seaplane_float_dolly", -9300, -16850, 20), ("seaplane_float_dolly", -8250, -16900, 160),
    ("torpedo_trolley", -9050, -16350, 75), ("torpedo_trolley", -7500, -16480, 10),
    ("fuel_drum_cluster", -9500, -15450, 0), ("fuel_drum_cluster", -7350, -15550, 90),
    ("sign_board_no_flames", -7350, -15650, 270),
    ("aa_gun_25mm_twin", -9600, -15000, 90), ("sandbag_ring_half", -9600, -15000, 90, "nested"),
    ("searchlight_150cm", -9340, -15020, 60),
    ("sandbag_wall", -8900, -15900, 0), ("sandbag_wall", -9700, -16500, 90), ("sandbag_wall", -7900, -16550, 0),
    ("sandbag_wall", -8500, -15400, 30), ("sandbag_wall", -7000, -15500, 150),
    ("utility_pole", -11000, -15300, 270), ("utility_pole", -10250, -15300, 270),
    ("utility_pole", -9500, -15300, 270), ("utility_pole", -8750, -15300, 270),
    ("utility_pole", -8000, -15300, 270), ("utility_pole", -7250, -15300, 270),
    # --- Oil tank farm ---
    ("fuel_drum_cluster", -6790, -10480, 30), ("fuel_drum_cluster", -5350, -9650, 100),
    ("sign_board_no_flames", -6560, -10300, 0),
    ("sandbag_wall", -6520, -8800, 20), ("sandbag_wall", -5200, -9000, 90), ("sandbag_wall", -7090, -10480, 60),
    ("aa_gun_25mm_twin", -5640, -10790, 300), ("sandbag_ring_half", -5640, -10790, 300, "nested"),
    # --- Dublon Town ---
    ("jp_rain_cistern", -350, -4480, 180, "plot"), ("school_hoanden", -250, -4290, 270),
    ("jp_rain_cistern", 1196, -4030, 180, "plot"),
    ("market_stall", 1250, -5050, 90), ("market_stall", 1540, -5050, 90), ("shop_kanban_ice", 1330, -5005, 0),
    ("handcart_rearcar", 560, -5130, 80), ("copra_drying_tray", 1090, -5150, 90),
    ("fish_drying_rack", 2440, -5120, 0), ("shop_kanban_barber", 2392, -4990, 0),
    ("cookhouse_kamado", 2270, -4212, 180), ("ceramic_jar_cluster", 2180, -4205, 0),
    ("air_raid_dugout", 900, -3720, 270), ("sign_board_air_raid_shelter", 1040, -3890, 270),
    ("burned_shop_ruin", 3340, -4190, 0),
    # --- 1928 civil hospital ---
    ("jp_rain_cistern", 5870, -1388, 180, "plot"), ("stretcher_trestle", 6050, -1700, 0, "plot"),
    ("stretcher_trestle", 6340, -1705, 8, "plot"), ("air_raid_dugout", 6900, -1900, 180),
    # --- Shinto shrine ---
    ("sake_barrel_stack", 9140, -3004, 90),
    # --- Comms Ridge ---
    ("searchlight_150cm", -610, 1420, 45), ("fuel_drum_cluster", -1385, 1420, 0),
    ("sandbag_wall", -1250, 1010, 0), ("utility_pole", -1330, 1130, 0),
    ("jp_rain_cistern", -870, 1518, 180, "plot"),
    # --- Roro compound ---
    ("sandbag_wall", -12200, 5750, 90), ("palm_log_pile", -12300, 6050, 30),
    ("fuel_drum_cluster", -11420, 6230, 0), ("sentry_box", -12590, 5470, 0),
    # --- 4th Fleet HQ ---
    ("jp_rain_cistern", -2458, 13300, 180, "plot"), ("searchlight_150cm", -1500, 13500, 30),
    ("air_raid_dugout", -1850, 13660, 270),
    # --- Citadel plateau ---
    ("searchlight_150cm", -3900, 17950, 320), ("aa_gun_25mm_twin", -5100, 17700, 180),
    ("sandbag_ring_half", -5100, 17700, 180, "nested"),
    # --- Naval hospital ---
    ("stretcher_trestle", 10180, 15385, 5), ("stretcher_trestle", 10700, 15375, 175),
    ("stretcher_trestle", 9600, 15385, 0), ("jp_rain_cistern", 9238, 15650, 180, "plot"),
    ("jp_rain_cistern", 11512, 15650, 0, "plot"),
    # --- Nenengua battery ---
    ("aa_gun_25mm_twin", 15230, -1760, 225), ("sandbag_ring_half", 15230, -1760, 225, "nested"),
    ("searchlight_150cm", 15880, -590, 70), ("fuel_drum_cluster", 15960, -1560, 0),
]

# Landing barges broached on the gentlest beaches, lying along the waterline: (x, y, yaw).
BARGE_BEACHES = [(1792, -7040, 179), (2816, 1504, 19), (416, -6976, 180), (-7872, 3488, -8)]

# Tunnel fittings at fixed floor heights: (prop, x, y, floor key, yaw).
TUNNEL_DRESSING = [
    ("seaplane_float_dolly", -8860, -13640, "cav", 90), ("torpedo_trolley", -9560, -13420, "cav", 90),
    ("fuel_drum_cluster", -8850, -13420, "cav", 0),
    ("radio_set_table", -4690, 1250, "t1", 270), ("rifle_rack", -4918, 1850, "t1", 90),
    ("wall_map_board", -13200, 5818, "roro", 0), ("radio_set_table", -13440, 5802, "roro", 0),
    ("rifle_rack", -13150, 5370, "roro", 180), ("mess_table_set", -13150, 5480, "roro", 0),
    ("hinomaru_wall_flag", -13036.5, 5750, "roro", 180),
    ("rifle_rack", -3600, 15910, "t4", 0),
]

# Warm lamps: (x, y, floor key or absolute z, height above floor, intensity).
LAMPS = [
    (-9200, -13400, "cav", 170, 420), (-9200, -13700, "cav", 170, 380), (-8300, -13220, "cav", 130, 300),
    (-4800, 1300, "t1", 120, 300), (-4800, 2100, "t1", 120, 300),
    (-13360, 5600, "roro", 104, 320), (-13400, 4800, "roro_west", 150, 260),
    (-3600, 15790, "t4", 120, 280), (-3600, 14900, "t4", 130, 260),
]

# Looping ambience from the stock sound set: (x, y, height above ground or None for absolute, noise, volume, radius).
SPEAKERS = [
    (-8600, -18300, 80, "sound/world/wind_ocean.wav", 120, 1800),
    (2000, -6900, 60, "sound/world/wind_ocean.wav", 110, 1800),
    (-1600, 5800, 140, "sound/world/wind_ocean.wav", 120, 2000),
    (-17800, 4200, 100, "sound/world/wind_ocean.wav", 110, 1600),
    (-4600, 12400, 100, "sound/world/wind_ocean.wav", 110, 1600),
    (8600, 12900, 100, "sound/world/wind_ocean.wav", 110, 1600),
    (1400, 9900, 110, "sound/world/water_02.wav", 110, 1200),
    (-3600, -11000, 100, "sound/world/water_02.wav", 110, 1200),
    (15900, -1400, 60, "sound/world/machine_02.wav", 140, 700),
    (-13440, 5822, 40, "sound/world/radio_static_02.wav", 120, 520),
    (-9200, -13000, 150, "sound/world/dripping_01.wav", 120, 700),
    (-13400, 4700, 120, "sound/world/dripping_02.wav", 120, 600),
    (2270, -4230, 30, "sound/world/fire_01.wav", 110, 360),
    (1400, -4000, 190, "sound/world/hum.wav", 60, 300),
]


def _road_frame(road: str, s: float):
    """Centreline point and unit tangent `s` units along a road."""
    pts = terrain.ROADS[road]
    acc = 0.0
    for a, b in zip(pts[:-1], pts[1:]):
        seg = math.hypot(b[0] - a[0], b[1] - a[1])
        if s <= acc + seg or b is pts[-1]:
            t = max(0.0, min(seg, s - acc))
            tx, ty = (b[0] - a[0]) / seg, (b[1] - a[1]) / seg
            return a[0] + tx * t, a[1] + ty * t, tx, ty
        acc += seg
    raise ValueError(road)


def _seg_dist(px, py, ax, ay, bx, by):
    dx, dy = bx - ax, by - ay
    ll = dx * dx + dy * dy
    t = 0.0 if ll == 0 else max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / ll))
    return math.hypot(ax + t * dx - px, ay + t * dy - py)


def _foot_key(name: str) -> str:
    if name.startswith("shop_kanban_"):
        return "shop_kanban"
    if name.startswith("sign_board_"):
        return "sign_board"
    return name


class Dresser:
    def __init__(self, *, entities, entity_block, fmt, add_prop, add_interior, ground_z, floors):
        self.entities, self.entity_block, self.fmt = entities, entity_block, fmt
        self.add_prop, self.add_interior, self.gz, self.floors = add_prop, add_interior, ground_z, floors
        self.placed: list[tuple[float, float, float]] = []
        self.skipped: list[str] = []
        self.count: dict[str, int] = {}
        self.floored: list[tuple[str, float, float, float]] = []
        self.keep: list[tuple[float, float, float]] = []
        self.solid: list[tuple[float, float, float]] = []
        for ent in entities:
            cls = re.search(r'"classname" "([^"]+)"', ent)
            org = re.search(r'"origin" "([-\d.]+) ([-\d.]+) ([-\d.]+)"', ent)
            if not cls or not org:
                continue
            x, y = float(org.group(1)), float(org.group(2))
            name = cls.group(1)
            if name in KEEP_CLEAR:
                self.keep.append((x, y, KEEP_CLEAR[name]))
            elif name == "misc_gltf_prop":
                model = re.search(r'"model" "([^"]+)"', ent).group(1)
                if "/buildings/" in model or "/tunnels/" in model or "camo_net" in model:
                    continue  # plots are covered by BUILDING_CLEAR_BOXES; tunnels are underground
                if '"lod1_dist" "1536"' in ent:
                    continue  # furniture on a building or tunnel floor (add_interior), not on the ground
                r = 488 if "oil_tank" in model else 170 if "revetment" in model else 150 if "outcrop" in model else \
                    110 if ("pillbox" in model or "wreck" in model or "crane" in model) else 45
                self.solid.append((x, y, r))
        # Axis-aligned bounds of every brush in the map so far (world and brush entities).
        self.brushes: list[tuple[float, float, float, float, float, float]] = []
        point = re.compile(r"\( (-?[\d.]+) (-?[\d.]+) (-?[\d.]+) \)")
        for ent in entities:
            for block in re.findall(r"\{\n((?:\( [^\n]+\n)+)\}", ent):
                if "textures/common/trigger" in block or "textures/common/hint" in block:
                    continue
                pts = [tuple(map(float, m)) for m in point.findall(block)]
                xs, ys, zs = zip(*pts)
                if max(xs) - min(xs) < 6000 and max(ys) - min(ys) < 6000:
                    self.brushes.append((min(xs), min(ys), min(zs), max(xs), max(ys), max(zs)))
        self.roads = [(a[0], a[1], b[0], b[1]) for pts in terrain.ROADS.values() for a, b in zip(pts[:-1], pts[1:])]
        self.paths = [(w, a[0], a[1], b[0], b[1]) for w, pts in terrain.PATHS for a, b in zip(pts[:-1], pts[1:])]
        # Building plots, shrunk from the grass-clear margin back to roughly the walls.
        self.plots = [(cx - hx + 44, cy - hy + 44, cx + hx - 44, cy + hy - 44)
                      for cx, cy, hx, hy in terrain.BUILDING_CLEAR_BOXES if hx > 150]

    # ------------------------------------------------------------------
    def _samples(self, name, x, y, yaw):
        hx, hy, _ = FOOT.get(_foot_key(name), (36, 36, 0))
        c, s = math.cos(math.radians(yaw)), math.sin(math.radians(yaw))
        nx = 5 if hx > 60 else 3
        ny = 5 if hy > 60 else 3
        out = []
        for i in range(nx):
            for j in range(ny):
                px, py = hx * (2 * i / (nx - 1) - 1), hy * (2 * j / (ny - 1) - 1)
                out.append((x + px * c - py * s, y + px * s + py * c))
        return out

    def check(self, name, x, y, yaw, nested=False, on_plot=False, on_road=False, on_path=False):
        """Ground height for the piece, or the reason it cannot stand there."""
        key = _foot_key(name)
        hx, hy, skirt = FOOT.get(key, (36, 36, 0))
        pts = self._samples(name, x, y, yaw)
        zs = [self.gz(px, py) for px, py in pts]
        drop = max(zs) - min(zs)
        if min(zs) < 12.0 and key != "barge_wreck_daihatsu":
            return None, f"wet ground (z {min(zs):.0f})"
        if skirt > 0:
            if drop > skirt + 4.0:
                return None, f"slope: drop {drop:.0f} over footprint, skirt {skirt}"
            z = max(zs) + SKIRT_OFFSETS.get(key, -1.0)
        else:
            if drop > SLOPE_SLACK.get(key, 14.0):
                return None, f"slope: drop {drop:.0f} under a legged prop"
            z = self.gz(x, y) if drop > 4.0 else max(zs)
        for px, py in pts:
            for ax, ay, bx, by in self.roads:
                if abs(px - ax) > 2600 and abs(px - bx) > 2600:
                    continue
                if _seg_dist(px, py, ax, ay, bx, by) < (80.0 if on_road else terrain.ROAD_HALF_WIDTH + 4.0):
                    return None, "on a road"
            for w, ax, ay, bx, by in self.paths:
                if not on_path and _seg_dist(px, py, ax, ay, bx, by) < w + 6.0:
                    return None, "on a footpath"
            if not on_plot:
                for x0, y0, x1, y1 in self.plots:
                    if x0 < px < x1 and y0 < py < y1:
                        return None, "inside a building plot"
        zlo, zhi = min(zs) - 4.0, max(zs) + 70.0
        for x0, y0, z0, x1, y1, z1 in self.brushes:
            if z1 < zlo or z0 > zhi:
                continue
            if any(x0 - 4.0 < px < x1 + 4.0 and y0 - 4.0 < py < y1 + 4.0 for px, py in pts):
                return None, f"inside the brush at ({(x0 + x1) / 2:.0f}, {(y0 + y1) / 2:.0f})"
        rad = max(hx, hy)
        for kx, ky, kr in self.keep:
            if math.hypot(kx - x, ky - y) < kr + min(rad, 150):
                return None, f"within {kr + min(rad, 150):.0f} of the gameplay entity at ({kx:.0f}, {ky:.0f})"
        small = min(hx, hy)
        for sx, sy, sr in self.solid:
            if math.hypot(sx - x, sy - y) < sr + small:
                return None, f"overlaps the existing prop at ({sx:.0f}, {sy:.0f})"
        if not nested:
            for sx, sy, sr in self.placed:
                if math.hypot(sx - x, sy - y) < sr + small:
                    return None, "overlaps other dressing"
        return z, ""

    def put(self, name, x, y, yaw, z, record=True):
        key = _foot_key(name)
        big = key in BIG
        self.add_prop(PROP.format(name), x, y, z, yaw=yaw % 360.0, lod1_dist=3072.0 if big else 1792.0,
                      occluder=key in FLOORED or key in ("octagonal_water_tank", "barge_wreck_daihatsu"))
        self.count[key] = self.count.get(key, 0) + 1
        if record:
            hx, hy, _ = FOOT.get(key, (36, 36, 0))
            self.placed.append((x, y, min(hx, hy)))
            if key in FLOORED:
                self.floored.append((name, x, y, yaw))

    def ground(self, name, x, y, yaw=0.0, where="", nested=False, on_plot=False, on_road=False, on_path=False):
        z, why = self.check(name, x, y, yaw, nested=nested, on_plot=on_plot, on_road=on_road, on_path=on_path)
        if z is None:
            self.skipped.append(f"{where or 'site'}: {name} at ({x:.0f}, {y:.0f}) - {why}")
            return False
        self.put(name, x, y, yaw, z)
        return True

    # ------------------------------------------------------------------
    def road_poi(self, road, s, side, template, opts):
        r0, items = TEMPLATES[template](**opts)
        cx, cy, tx, ty = _road_frame(road, s)
        nx, ny = (-ty, tx) if side == "L" else (ty, -tx)
        ax, ay = -nx, -ny                       # cluster +X: toward the road
        base = math.degrees(math.atan2(ay, ax))
        where = f"{road}@{s}{side} {template}"
        for extra in (0, 50, 110, 180):         # step back from the road until the anchor fits
            ox, oy = cx + nx * (r0 + extra), cy + ny * (r0 + extra)
            name, lx, ly, lyaw = items[0][:4]
            z, why = self.check(name, ox + lx * ax - ly * ay, oy + lx * ay + ly * ax, base + lyaw,
                                on_road="road" in items[0][4:])
            if z is not None or "road" in items[0][4:]:
                break
        if z is None:
            self.skipped.append(f"{where}: no site ({why})")
            return None
        for item in items:
            name, lx, ly, lyaw = item[:4]
            self.ground(name, ox + lx * ax - ly * ay, oy + lx * ay + ly * ax, base + lyaw, where=where,
                        nested="nested" in item[4:], on_road="road" in item[4:])
        return ox, oy, base

    def downhill(self, x, y, target_z, limit=1100.0):
        """Walk down the fall line from (x, y) until the ground reaches target_z."""
        d = 0.0
        while d < limit:
            z = self.gz(x, y)
            if z <= target_z:
                return x, y
            gx = self.gz(x + 24, y) - self.gz(x - 24, y)
            gy = self.gz(x, y + 24) - self.gz(x, y - 24)
            g = math.hypot(gx, gy)
            if g < 0.05:
                return None
            x, y, d = x - gx / g * 24.0, y - gy / g * 24.0, d + 24.0
        return None

    def shore_tangent(self, x, y):
        gx = self.gz(x + 48, y) - self.gz(x - 48, y)
        gy = self.gz(x, y + 48) - self.gz(x, y - 48)
        return math.degrees(math.atan2(gx, -gy))  # along the contour

    def beach_canoes(self, ox, oy, where):
        hit = self.downhill(ox, oy, 34.0)
        if hit is None:
            return
        bx, by = hit
        yaw = self.shore_tangent(bx, by)
        done = 0
        for k, along in enumerate((-170, 170, -420, 420, -680, 680)):   # first two level spots along the strand
            c, s = math.cos(math.radians(yaw)), math.sin(math.radians(yaw))
            hit = self.downhill(bx + along * c, by + along * s, 34.0, limit=300.0)
            if hit is None:
                continue
            cyaw = self.shore_tangent(*hit) + (8 if k % 2 else 172)
            if self.check("outrigger_canoe", hit[0], hit[1], cyaw)[0] is not None:
                self.ground("outrigger_canoe", hit[0], hit[1], cyaw, where=where + " beach")
                done += 1
                if done == 2:
                    break
        if done:
            self.speaker(bx, by, 50, "sound/world/water_01.wav", 110, 900)
        else:
            self.skipped.append(f"{where} beach: no level strand for canoes")

    def speaker(self, x, y, up, noise, volume, radius, z=None):
        zz = (self.gz(x, y) if z is None else z) + up
        self.entities.append(self.entity_block({
            "classname": "target_speaker", "origin": f"{self.fmt(x)} {self.fmt(y)} {self.fmt(zz)}",
            "noise": noise, "volume": str(volume), "radius": str(radius), "spawnflags": "1"}))
        self.count["target_speaker"] = self.count.get("target_speaker", 0) + 1


def emit(*, entities, entity_block, fmt, add_prop, add_interior, ground_z, floors) -> None:
    d = Dresser(entities=entities, entity_block=entity_block, fmt=fmt, add_prop=add_prop,
                add_interior=add_interior, ground_z=ground_z, floors=floors)

    # 1. Named sites first, so the roadside pass works around them.
    for item in SITE_DRESSING:
        name, x, y, yaw = item[:4]
        d.ground(name, x, y, yaw, nested="nested" in item[4:], on_plot="plot" in item[4:], on_path="path" in item[4:])

    # 2. Roadside points of interest, pole lines, pipeline and standalone signs.
    for road, s, side, template, opts in ROAD_POIS:
        site = d.road_poi(road, s, side, template, opts)
        if site and template == "hamlet":
            if opts.get("coastal"):
                d.beach_canoes(site[0], site[1], f"{road}@{s}")
            d.speaker(site[0], site[1], 140, "sound/world/wind_forest.wav", 90, 1100)
    for road, s0, s1, step, side, r, name, yaw_rel in ROAD_RUNS:
        s = s0
        while s <= s1:
            cx, cy, tx, ty = _road_frame(road, s)
            nx, ny = (-ty, tx) if side == "L" else (ty, -tx)
            base = math.degrees(math.atan2(-ny, -nx))
            d.ground(name, cx + nx * r, cy + ny * r, base + yaw_rel, where=f"{road}@{s:.0f}{side} run")
            s += step

    # 3. Beached landing barges: the open well is waist-high cover on an otherwise bare beach.
    for x, y, yaw in BARGE_BEACHES:
        z, why = d.check("barge_wreck_daihatsu", x, y, yaw)
        if z is None:
            d.skipped.append(f"barge at ({x:.0f}, {y:.0f}) - {why}")
            continue
        low = min(ground_z(px, py) for px, py in d._samples("barge_wreck_daihatsu", x, y, yaw))
        d.put("barge_wreck_daihatsu", x, y, yaw, low + 12.0)   # keel buried, well floor above the sand
        d.speaker(x, y, 60, "sound/world/water_01.wav", 110, 900)

    # 4. Tunnels and fixed floors.
    for name, x, y, floor, yaw in TUNNEL_DRESSING:
        add_prop(PROP.format(name), x, y, floors[floor], yaw=yaw, lod1_dist=1536.0, occluder=False)
        d.count[name] = d.count.get(name, 0) + 1
    for x, y, floor, up, intensity in LAMPS:
        entities.append(entity_block({"classname": "light", "origin": f"{fmt(x)} {fmt(y)} {fmt(floors[floor] + up)}",
                                      "light": str(intensity), "_color": "1.0 0.82 0.52"}))
    for x, y, up, noise, volume, radius in SPEAKERS:
        d.speaker(x, y, up, noise, volume, radius)
    # Keep the two loops quiet and local to their equipment inside the generator hall.
    d.speaker(-4720, 1700, 60, "sound/world/machine_02.wav", 32, 320, z=floors["t1"])
    d.speaker(-4690, 1250, 40, "sound/world/radio_static_01.wav", 20, 192, z=floors["t1"])

    # Report.
    total = sum(v for k, v in d.count.items() if k != "target_speaker")
    print(f"Set dressing: {total} props, {len(LAMPS)} lamps, {d.count.get('target_speaker', 0)} speakers; "
          f"{len(d.skipped)} placements skipped")
    for line in d.skipped:
        print("  skipped " + line)
    need = []
    for name, x, y, yaw in d.floored:
        hx, hy, _ = FOOT[name]
        c, s = abs(math.cos(math.radians(yaw))), abs(math.sin(math.radians(yaw)))
        box = (round(x), round(y), round(hx * c + hy * s + 40), round(hx * s + hy * c + 40))
        if not any(abs(box[0] - g[0]) <= 8 and abs(box[1] - g[1]) <= 8 for g in GRASS_CLEAR):
            need.append(box)
    if need:
        print("  dressing_plots.GRASS_CLEAR is missing plots for:")
        for box in need:
            print(f"    {box},")
