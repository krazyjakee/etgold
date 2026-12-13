#!/usr/bin/env python3
"""Dublon Island (dublonisland) Phase 0 terrain generator.

Deterministic, reproducible generator for:
  * 16 seamless 16-bit EHF1 heightfield tiles   terrain/tile_{col}{row}_height.png (257x257)
  * 16 RGBA splat masks                          src/maps/dublonisland/splat_{row*4+col}.png (512x512)
  * world-aligned grass mask                     src/maps/dublonisland/grass_mask.png (1024x1024)
  * verification                                 terrain/site_elevations.json, terrain/preview_heightmap.png

Coordinates follow COORDINATES.md: id Tech 3 Z-up, X east, Y north, 32 u = 1 m.
World footprint [-32768, 32768]^2, 4x4 tiles of 16384 u, 257 samples per tile (64 u spacing),
min_z = -512, max_z = 3584 (uint16 0..65535). Row 0 of every image = min_y.

Heights are authored on one master 1025x1025 grid and sliced with shared borders
([r*256 : r*256+257, c*256 : c*256+257]), so tiles are seam-free by construction.

Pipeline:
  1. Coastline polygon (+ noise) -> signed distance field.
  2. Land = beach + volcanic cones/ridges (soft max) + ridged/fBm detail.
     Sea  = reef lip + shelf + deep lagoon; Mwanon Bay basin; mangrove lagoon; reef shoals.
  3. Constraints (POI pads, seabed zones, ramps, graded roads, tunnel overburden, boom channel,
     sandbar) are blended in with a screened-Poisson correction field, then POI pads are
     hard-set so every pad is exactly flat.
  4. Splats / grass mask are derived from the final heights, slope, roads and pad materials.

Usage:  python3 -I scripts/generate_terrain.py   (from anywhere; paths are relative to this file)
Requires numpy, scipy, Pillow.
"""

from __future__ import annotations

import json
import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy import ndimage
from scipy.sparse import csr_matrix, diags
from scipy.sparse.linalg import cg

from dressing_plots import GRASS_CLEAR
from town import SHOPS
from tunnel_portals import CELL, PORTALS

# --------------------------------------------------------------------------------------------
# Constants
# --------------------------------------------------------------------------------------------
MAP_DIR = Path(__file__).resolve().parent.parent
TERRAIN_DIR = MAP_DIR / "terrain"
SPLAT_DIR = MAP_DIR / "src" / "maps" / "dublonisland"

WORLD_MIN = -32768.0
WORLD_SIZE = 65536.0
N = 1025  # master grid samples per axis
H = WORLD_SIZE / (N - 1)  # 64 u spacing
TILES = 4
TILE_RES = 257
MIN_Z = -512.0
MAX_Z = 3584.0
SPLAT_RES = 512  # per tile
SPLAT_WORLD = SPLAT_RES * TILES  # 2048 texels across the world (32 u each)
GRASS_RES = 1024
SDF_RES = 4097  # 16 u coastline raster
SDF_STEP = WORLD_SIZE / (SDF_RES - 1)

# Island land must stay inside this box (COORDINATES.md header).
LAND_BOX = (-20500.0, 20500.0, -19500.0, 20500.0)

# Grid coordinates (row = y, col = x)
_AX = WORLD_MIN + np.arange(N) * H
GX, GY = np.meshgrid(_AX, _AX)  # GX[row, col] = x, GY[row, col] = y


def smoothstep(e0, e1, x):
    t = np.clip((x - e0) / (e1 - e0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def lerp(a, b, t):
    return a + (b - a) * t


# --------------------------------------------------------------------------------------------
# Noise (lattice + cubic interpolation; evaluable at arbitrary world coordinates)
# --------------------------------------------------------------------------------------------
_LATTICES: dict[tuple[int, float], np.ndarray] = {}


def noise(xs, ys, cell, seed):
    """Smooth gradient-free value noise in roughly [-1, 1] with feature size `cell` (u)."""
    key = (seed, cell)
    if key not in _LATTICES:
        n = int(math.ceil(WORLD_SIZE / cell)) + 8
        lat = np.random.default_rng(seed).standard_normal((n, n))
        _LATTICES[key] = lat / 1.6
    lat = _LATTICES[key]
    ci = (np.asarray(xs) - WORLD_MIN) / cell + 4.0
    ri = (np.asarray(ys) - WORLD_MIN) / cell + 4.0
    return ndimage.map_coordinates(lat, [ri, ci], order=3, mode="nearest")


def fbm(xs, ys, octaves, seed):
    out = np.zeros(np.shape(xs))
    for i, (cell, amp) in enumerate(octaves):
        out += amp * noise(xs, ys, cell, seed * 7919 + i * 104729)
    return out


def ridged(xs, ys, octaves, seed):
    out = np.zeros(np.shape(xs))
    for i, (cell, amp) in enumerate(octaves):
        n = noise(xs, ys, cell, seed * 6007 + i * 7727)
        out += amp * ((1.0 - np.clip(np.abs(n), 0, 1)) ** 2 - 0.45)
    return out


# --------------------------------------------------------------------------------------------
# Geography: coastline polygons
# --------------------------------------------------------------------------------------------
# Main island outline (counter-clockwise), traced around Mwanon Bay, the north-pier and
# hospital-pier inlets, the east boom channel mouth and the West Submarine Cove.
ISLAND = [
    # --- south coast: Nukan seaplane base ---
    (-14400, -16400), (-13300, -16900), (-12400, -17500), (-11600, -17600), (-5800, -17600),
    # --- Kokuso crane dock basin, then north along the SE coast past the fuel dock ---
    (-5550, -17250), (-5200, -16700), (-4950, -15600), (-5050, -14300), (-5050, -12900),
    (-5150, -11800), (-5000, -10500), (-4500, -9750), (-3600, -9500), (-2400, -9250),
    (-1300, -8300), (-800, -7300),
    # --- Dublon Town harbor waterfront & seawall headland ---
    (0, -7000), (1800, -7150), (3600, -7000), (4500, -6600), (4900, -6150), (5700, -6150),
    # --- Nenengua south coast & east cliffs ---
    (7200, -6200), (9200, -6450), (11200, -6250), (13200, -6450), (15200, -6000),
    (17000, -5500), (18600, -4600), (19500, -3200), (19800, -1500), (19750, 200), (19400, 1700),
    # --- boom channel south bank, then Mwanon Bay south shore ---
    (17500, 1950), (15000, 2050), (13000, 1900), (12000, 1700), (10000, 1450), (8000, 1350),
    (6200, 1300), (4000, 1500), (2500, 1750), (1000, 2050), (-400, 2250), (-1600, 2350),
    (-2600, 2500), (-3500, 2850), (-5000, 3450), (-6200, 3700),
    # --- west mangrove lagoon (south, west and north shores) ---
    (-7400, 3500), (-8500, 3350), (-9100, 4100), (-9300, 6000), (-9150, 8000), (-8800, 9500),
    (-8000, 10000), (-7000, 10150),
    # --- bay north shore with the Axis north-pier inlet ---
    (-6000, 10150), (-5650, 10400), (-5750, 11600), (-5700, 12800), (-5200, 13450),
    (-4200, 13500), (-3550, 12950), (-3400, 11800), (-3000, 10500), (-2300, 9900),
    (-1600, 9800), (-800, 9950),
    # --- signal pier cove ---
    (200, 10300), (500, 10950), (1400, 11100), (2300, 10900), (2700, 10300), (3800, 10100),
    (5200, 10450), (6400, 10650),
    # --- hospital pier inlet ---
    (7500, 11200), (7650, 12600), (8100, 13650), (9000, 13800), (9650, 13100), (9650, 11800),
    (10400, 10700), (11500, 9900),
    # --- Kuchua south-west shore, boom channel north bank ---
    (12100, 8200), (11900, 6200), (12300, 5000), (14000, 4850), (16000, 4950), (18000, 4800),
    (19300, 5000),
    # --- Kuchua east coast ---
    (19650, 7000), (19300, 9500), (19550, 12000), (19050, 14500), (17900, 16300),
    # --- NE shoreline pillbox & north coast ---
    (16400, 17600), (15650, 18250), (14400, 18900), (12000, 19300), (9000, 19450),
    (6000, 19650), (3000, 19850), (0, 19950), (-3000, 20100), (-5000, 20250), (-7000, 20150),
    # --- Tonofefan NW flank ---
    (-10000, 19800), (-13000, 19200), (-16000, 17800), (-18200, 15600), (-19300, 12500),
    (-19600, 9000), (-19500, 6400),
    # --- West Submarine Cove ---
    (-19100, 5650), (-17900, 5250), (-17250, 4850), (-17050, 4200), (-17250, 3550),
    (-17900, 3150), (-19100, 2750),
    # --- west coast below Mt. Tonomwan ---
    (-19600, 1000), (-19700, -2000), (-19500, -5000), (-19600, -8000), (-19000, -11000),
    (-17800, -13600), (-16000, -15400),
]

# Mangrove mud spits on either side of the West Footbridge channel (land, ~+12 u).
W_SPIT_SOUTH = [(-7050, 3550), (-6550, 3600), (-6560, 4880), (-7040, 4880)]
W_SPIT_NORTH = [(-7040, 5520), (-6560, 5520), (-6550, 10200), (-7050, 10200)]

# Depth-style regions (sea cells only)
BAY_POLY = [(-6800, 900), (12600, 900), (12600, 14200), (-6800, 14200)]
MANGROVE_POLY = [(-9800, 2600), (-6800, 2600), (-6800, 10800), (-9800, 10800)]

# Outer reef shoals (x, y, radius, crest_z) — kept off the main circumnavigation lane.
SHOALS = [
    (3000, -14500, 1500, -36), (7600, -12000, 900, -44), (12500, -11000, 1300, -40),
    (-25500, -21000, 2000, -40), (-26500, -9000, 1000, -48), (24500, -22500, 1500, -40),
    (26500, 9500, 1100, -44), (25000, 24000, 1600, -40), (6000, 25500, 1300, -44),
    (-15000, 26500, 1700, -40), (-27000, 21000, 1200, -48), (-1000, -26500, 1400, -40),
]

# Cliff zones: (x, y, radius, strength) -> steep coastal ramp, no beach.
CLIFFS = [
    (-20000, -5000, 4800, 1.0), (-19500, -10500, 2600, 0.7), (-19500, 12500, 4200, 1.0),
    (-15000, 18800, 3200, 0.85), (-4400, 20300, 2600, 1.0), (20100, -1500, 3800, 1.0),
    (17000, -5900, 2600, 0.6), (19800, 11000, 3000, 0.55), (-3600, 3000, 1000, 0.55),
    (-19600, 600, 1400, 0.7), (-19400, 7800, 1500, 0.7),
]

# Extra reef-shelf width: (x, y, radius, strength)
REEF_ZONES = [
    (6000, -11000, 9000, 1.0), (-2000, -20500, 6000, 0.7), (22500, 9000, 5000, 0.8),
    (-22000, -16000, 6000, 0.8), (8000, 21500, 7000, 0.6), (-22500, 3000, 4000, 0.35),
]

# --------------------------------------------------------------------------------------------
# Land relief features (pre-pad).  Cones: (x, y, peak, radius, power)
# Ridges: ([(x, y, h), ...], half_width, power)
# --------------------------------------------------------------------------------------------
CONES = [
    (-12800, -4400, 2900, 8200, 1.9),   # Mt. Tonomwan (peak 2800 after detail)
    (-12200, 9200, 2480, 5200, 1.85),   # Mt. Tonofefan (peak 2400)
    (15600, -1200, 1380, 4600, 1.25),   # Nenengua hill (AA battery)
    (-1000, 800, 300, 2400, 1.2),       # Comms Ridge knoll
    (15600, 10600, 600, 5200, 1.4),     # Kuchua east hills
    (10800, 15400, 360, 4400, 1.0),     # Naval hospital plateau
    (4200, 15200, 360, 4200, 1.2),      # Kuchua north-central hills
]
RIDGES = [
    # Central-west volcanic spine (Tonomwan -> Roro pass -> HQ knoll -> Tonofefan)
    ([(-12800, -4400, 2700), (-13300, -500, 1350), (-13600, 2600, 980), (-13900, 4300, 430),
      (-13450, 5600, 980), (-13350, 7600, 1450), (-12200, 9200, 2350)], 2300, 1.6),
    # Tonomwan south spur -> Tunnel 2 south ridge above the seaplane base
    ([(-12600, -6500, 2000), (-10800, -9800, 950), (-9300, -12800, 560), (-7400, -12800, 520),
      (-5800, -12500, 300)], 1900, 1.4),
    ([(-11800, -13300, 520), (-9300, -12800, 560)], 1500, 1.4),
    # Tonomwan east spur towards the comms ridge / Tunnel 1 ridge
    ([(-11000, -3000, 1500), (-8800, -1600, 1000), (-6600, 0, 680), (-4800, 1900, 600),
      (-3450, 3050, 380)], 1500, 1.5),
    # Tonomwan west flank toward the coast
    ([(-12800, -4400, 2400), (-17200, -6000, 1000)], 2600, 1.6),
    # Nenengua west ridge: battery -> caves road -> shrine -> civil hospital
    ([(15600, -1200, 1300), (12800, -1900, 900), (9900, -2800, 520), (7600, -2000, 270),
      (5200, -2700, 120)], 2400, 1.3),
    # Citadel spine: gatehouse -> HQ -> mast -> knoll -> citadel -> Tonofefan NE flank
    ([(-1600, 11200, 170), (-2800, 14200, 470), (-3800, 15500, 900), (-4400, 17400, 760),
      (-7200, 17400, 950), (-9600, 12800, 1450), (-12200, 9200, 2300)], 2100, 1.4),
    # Kuchua ridge
    ([(12600, 6800, 360), (15600, 10600, 620), (17000, 14200, 500), (13200, 16800, 330)],
     2200, 1.3),
]

# --------------------------------------------------------------------------------------------
# POI pads (COORDINATES.md §2).  `spec` = the contract row, `adj` documents any change.
# kinds: circle(r) | rect(x0,x1,y0,y1) | plane (circle/rect with linear gradient)
# --------------------------------------------------------------------------------------------
def P(name, kind, z, splat=None, kill_grass=True, spec=None, adj=None, group="land", **kw):
    d = dict(name=name, kind=kind, z=z, splat=splat, kill_grass=kill_grass, spec=spec or {},
             adj=adj, group=group)
    d.update(kw)
    return d


PADS = [
    # ---------------- Stage 1 / south (land pads first; later entries win overlaps) --------
    P("Oil Tank Farm Plateau", "circle", 192, "mud", c=(-6400, -9600), r=1600,
      spec=dict(center=[-6400, -9600], z=192, radius=1600)),
    P("Dublon Town Center (flag_dublon_town)", "rect", 96, "sand",
      rect=(-800, 4112, -6300, -3300),
      spec=dict(center=[1400, -4800], z=96, radius="4912 x 3000 including the warehouse ramps")),
    P("Harbor Seawall (seawall_breach)", "circle", 64, "sand", c=(5200, -5400), r=512,
      spec=dict(center=[5200, -5400], z=64, radius=512)),
    P("1928 Chuuk Civil Hospital", "circle", 224, "jungle", False, c=(6200, -1600), r=640,
      spec=dict(center=[6200, -1600], z=224, radius=640)),
    P("Truk Shinto Shrine", "circle", 480, "sand", c=(9200, -2800), r=512,
      spec=dict(center=[9200, -2800], z=480, radius=512)),
    P("Nenengua AA Battery (aa_battery_sabotage)", "circle", 1280, "mud", c=(15600, -1200),
      r=900, spec=dict(center=[15600, -1200], z=1280, radius=1500),
      adj="flat radius 1500 -> 900: the Tunnel 5 road end (+14200,-1400,+1050) lies 1414 u "
          "from the battery centre, inside the 1500 u pad; 900 u keeps all 4 gun pits + "
          "fire control (360 u off-centre) flat and leaves a 514 u hairpin to climb 230 u"),
    P("Comms Ridge (flag_comms_ridge)", "circle", 256, "jungle", False, c=(-1000, 800), r=700,
      spec=dict(center=[-1000, 800], z=256, radius=1000),
      adj="flat radius 1000 -> 700: a 1000 u pad reaches Y=+1800 at the causeway line "
          "(X=-1600), i.e. the causeway's south head; 700 u leaves a graded approach ramp "
          "from +256 down to the +80 causeway deck"),
    P("Roro IJA 52nd Div HQ Courtyard (cp_roro)", "circle", 384, "mud", c=(-11800, 5800),
      r=950, spec=dict(center=[-11800, 5800], z=384, radius=1100),
      adj="flat radius 1100 -> 950: the Underground HQ (-13400,+5600) needs >= +768 "
          "surface only 1612 u from the courtyard centre; 950 u leaves a ~45 deg basalt "
          "cliff (cave-portal headwall) instead of a ~60 deg one"),
    P("4th Fleet Naval HQ (cipher_books)", "circle", 256, "sand", c=(-2000, 13200), r=750,
      spec=dict(center=[-2000, 13200], z=256, radius=1200),
      adj="flat radius 1200 -> 750: the Radio Mast pad (-2800,+14200,+448) is only 1281 u "
          "away, so a 1200 u pad would bury it; 750 u still clears the 832x448 u HQ "
          "footprint plus forecourt and leaves a 275 u basalt bluff up to the mast"),
    P("Axis HQ Command Citadel", "circle", 720, "mud", c=(-4400, 17400), r=1300,
      spec=dict(center=[-4400, 17400], z=720, radius=1300),
      adj="Keep the southern yard clear of the raised citadel stairwell and portal rim."),
    P("4th Fleet Naval Hospital (flag_hospital)", "rect", 320, "jungle", False,
      rect=(9200, 11600, 14300, 16100),
      spec=dict(center=[10400, 15200], z=320, radius="2400 x 1800 (full extents)"),
      adj="interpreted as full extents (X 9200..11600, Y 14300..16100): as half extents "
          "the plateau would overhang the Hospital Pier seabed zone (-160) with a 480 u cliff"),
    P("Hospital Munitions Rail Depot (hospital_munitions_dump)", "circle", 320, "mud",
      c=(13200, 16800), r=768, spec=dict(center=[13200, 16800], z=320, radius=768)),
    P("West Submarine Cove & Landing Beach", "plane", None, "sand", c=(-17800, 4200), r=900,
      grad=("x", -16900, 48.0, -18700, -160.0),
      spec=dict(center=[-17800, 4200], z="+48 -> -160", radius=900),
      adj="graded west-facing: +48 at X=-16900 to -160 at X=-18700 (1:8.7), waterline "
          "X~=-17315"),
    # ---------------- seabed zones ----------------
    P("Main Fuel Dock", "circle", -160, "sand", c=(-3600, -11000), r=1000, group="sea",
      spec=dict(center=[-3600, -11000], z=-160, radius=1000)),
    P("Axis North Pier", "circle", -160, "sand", c=(-4600, 12400), r=900, group="sea",
      spec=dict(center=[-4600, 12400], z=-160, radius=900)),
    P("Mwanon Bay Signal Pier (cipher_extraction)", "circle", -160, "sand", c=(1400, 9800),
      r=768, group="sea", spec=dict(center=[1400, 9800], z=-160, radius=768)),
    P("Hospital Pier", "circle", -160, "sand", c=(8600, 12600), r=768, group="sea",
      spec=dict(center=[8600, 12600], z=-160, radius=768)),
    P("Seaplane Central Pier", "rect", -160, "sand", rect=(-8900, -8300, -20200, -18200),
      group="sea", spec=dict(center=[-8600, -19200], z=-160, radius="600 x 2000 (full)")),
    P("Kokuso Crane & Coal Docks", "rect", -160, "sand", rect=(-5300, -3900, -18600, -17400),
      group="sea", spec=dict(center=[-4600, -18000], z=-160, radius="1400 x 1200 (full)")),
    P("Bay Footbridge West channel (bay_footbridge_w)", "rect", -64, "mud",
      rect=(-7150, -6450, 4880, 5520), group="sea",
      spec=dict(center=[-6800, 5200], z=-64, radius=640),
      adj="640 u N-S gap between two mangrove mud spits (X -7050..-6550, +12 u)"),
    P("Bay Footbridge East channel (bay_footbridge_e)", "rect", -64, "sand",
      rect=(4850, 5550, 6080, 6720), group="sea",
      spec=dict(center=[5200, 6400], z=-64, radius=640),
      adj="640 u N-S gap in a wadeable coral sandbar (crest Z=-16) spanning the bay at X=5200"),
    # Reclaimed shore sockets. Decks overlap these banks by one terrain cell.
    P("Kokuso landing", "rect", 60, "mud", rect=(-5740, -5320, -17260, -16880)),
    P("Fuel landing", "rect", 60, "mud", rect=(-3800, -3400, -9510, -9150)),
    P("Signal landing", "rect", 68, "sand", rect=(1190, 1610, 11040, 11440)),
    P("North landing", "rect", 60, "mud", rect=(-4820, -4380, 13420, 13850)),
    P("Hospital landing", "rect", 60, "sand", rect=(8410, 8790, 13710, 14020)),
    # ---------------- ramps / stairs ----------------
    P("West Seaplane Ramp", "plane", None, "sand", rect=(-10640, -9360, -19000, -17600),
      grad=("y", -17600, 56.0, -19000, -96.0),
      spec=dict(center=[-10000, -18200], z="+56 -> -96", radius="1280 x 1600"),
      adj="ramp starts at the apron's south edge (Y=-17600) and ends at Y=-19000 "
          "(1400 u, 1:9.2) so it doesn't overlap the +64 apron"),
    P("East Seaplane Ramp", "plane", None, "sand", rect=(-7840, -6560, -19000, -17600),
      grad=("y", -17600, 56.0, -19000, -96.0),
      spec=dict(center=[-7200, -18200], z="+56 -> -96", radius="1280 x 1600"),
      adj="same as west ramp (1:9.2)"),
    P("Truk Shrine Grand Stairs corridor", "plane", None, "sand",
      rect=(8000, 8700, -2960, -2640), grad=("x", 8000, 240.0, 8700, 480.0),
      spec=dict(center=[8000, -2800], z="+240 -> +480", radius="stair corridor"),
      adj="320 u wide graded corridor from the stair base (+8000,-2800,+240) to the "
          "shrine pad edge (+8700,+480), 19 deg; stairs themselves are brushes"),
    # ---------------- small pads (highest priority) ----------------
    P("Tunnel 2: Aircraft Cavern Portal", "circle", 72, "sand", c=(-9200, -14400), r=448,
      spec=dict(center=[-9200, -14400], z=72, radius=448),
      adj="pad overlaps the apron (+64) by 48 u at Y<-14800; the apron wins there "
          "(8 u lip at the portal threshold)"),
    P("Tunnel 2: Diesel Vault Exit", "circle", 160, "mud", c=(-7000, -13200), r=320,
      spec=dict(center=[-7000, -13200], z=160, radius=320)),
    P("Seaplane Apron (Main)", "rect", 64, "sand", rect=(-11600, -5800, -17600, -14800),
      spec=dict(center=[-8800, -16200], z=64, radius="X -11600..-5800, Y -17600..-14800")),
    P("Seaplane HQ Building", "circle", 64, "sand", c=(-11600, -16200), r=512,
      spec=dict(center=[-11600, -16200], z=64, radius=512)),
    P("Tunnel 1: Comms Tunnel South Portal", "circle", 128, "mud", c=(-3460, 968), r=240,
      spec=dict(center=[-3400, 900], z=128, radius=240)),
    P("Tunnel 1: Comms Tunnel North Portal", "circle", 128, "mud", c=(-6360, 2432), r=220,
      spec=dict(center=[-6360, 2432], z=128, radius=220)),
    P("Tunnel 3: Roro SE Portal Forecourt", "circle", 324, "mud", c=(-12080, 4440), r=220,
      spec=dict(center=[-12080, 4440], z=324, radius=220)),
    P("Tunnel 3: Roro West Portal Forecourt", "circle", 324, "mud", c=(-15280, 5600), r=220,
      spec=dict(center=[-15280, 5600], z=324, radius=220)),
    P("Tunnel 4: Citadel South Portal Forecourt", "circle", 512, "mud", c=(-3600, 13960), r=220,
      spec=dict(center=[-3600, 13960], z=512, radius=220)),
    P("Tunnel 4: Citadel Top Portal Forecourt", "circle", 720, "mud", c=(-4640, 15820), r=220,
      spec=dict(center=[-4640, 15820], z=720, radius=220)),
    P("4th Fleet Radio Mast (Event #6)", "circle", 448, "mud", c=(-2800, 14200), r=256,
      spec=dict(center=[-2800, 14200], z=448, radius=256)),
    P("AA Cliff Landslide Chokepoint (Event #3)", "circle", 960, "mud", c=(13800, 400), r=288,
      spec=dict(center=[13800, 400], z=960, radius=288)),
    P("4th Fleet Stone Gatehouse (causeway_gatehouse)", "circle", 128, "sand",
      c=(-1600, 10400), r=640, spec=dict(center=[-1600, 10400], z=128, radius=640),
      adj="pad edge reaches Y=+9760, 40 u past the causeway's north end (Y=+9800, deck +80): "
          "the causeway deck needs a 48 u ramp up onto the gatehouse apron"),
    P("NE Shoreline Pillbox", "circle", 96, "sand", c=(15200, 17800), r=192,
      spec=dict(center=[15200, 17800], z=96, radius="pillbox"),
      adj="192 u pad for the pillbox footprint on the NE shore"),
    P("Footbridge W south jetty head", "circle", 24, "mud", c=(-6800, 4630), r=150,
      spec=dict(center=[-6800, 4630], z=24, radius=150)),
    P("Footbridge W north jetty head", "circle", 24, "mud", c=(-6800, 5770), r=150,
      spec=dict(center=[-6800, 5770], z=24, radius=150)),
    P("Footbridge E south jetty head", "circle", 24, "sand", c=(5200, 5830), r=150,
      spec=dict(center=[5200, 5830], z=24, radius=150)),
    P("Footbridge E north jetty head", "circle", 24, "sand", c=(5200, 6970), r=150,
      spec=dict(center=[5200, 6970], z=24, radius=150)),
]

# Hard-set ring beyond each pad's nominal extent so bilinear sampling is flat to the edge.
PAD_RING = 96.0

# --------------------------------------------------------------------------------------------
# Roads (graded corridors, splat A, grass-free).  Points are (x, y) or (x, y, pinned_z).
# --------------------------------------------------------------------------------------------
ROADS = {
    "south_ring": [(-12400, -14900), (-11000, -14500), (-9200, -14050), (-8000, -13850),
                   (-7000, -13200), (-6700, -12100), (-6400, -10400), (-6400, -9600),
                   (-5000, -8600), (-3600, -8250), (-2200, -7600), (-800, -6000),
                   (-400, -5000), (200, -4850), (1400, -4800), (2360, -4770),
                   (2630, -4440), (3600, -4500), (4300, -4700), (4700, -5100), (5200, -5400)],
    "fuel_dock_spur": [(-6400, -9600), (-5300, -10050), (-5050, -10500)],
    "fuel_landing": [(-3600, -9250), (-3600, -8250)],
    "nenengua_climb": [(3600, -4500), (5000, -3200), (5730, -2400), (6200, -2290, 224), (7200, -2300),
                       (7700, -3200), (8600, -3900), (9800, -3950), (10800, -3000),
                       (11600, -2200, 700.0), (12900, -1700), (14200, -1400, 1050.0),
                       (14500, -2300), (15100, -2500), (15500, -2100), (15600, -1200)],
    "warehouse_lane": [(4300, -4700), (4230, -5220), (4048, -5220, 96)],
    "battery_north_switchback": [(15600, -1200), (15200, -300), (15600, 300), (14600, 700),
                                 (13800, 400), (12200, 550), (10600, 250), (9400, 450),
                                 (8000, 700), (6600, 650), (5200, 750)],
    "bay_south_shore": [(5200, 750), (3600, 800), (2000, 850), (600, 800), (-1000, 800)],
    "causeway_south_approach": [(-1000, 800), (-200, 1400), (-600, 2000), (-1600, 2150, 80.0)],
    "comms_to_tunnel1": [(-1000, 800), (-2600, 800), (-3400, 900)],
    "comms_to_town": [(-1000, 800), (-700, -1200), (-200, -3300), (1400, -4800)],
    "roro_coastal": [(-6200, 2900), (-7200, 3050), (-8600, 2850), (-9800, 3600),
                     (-10800, 4600), (-11800, 5800)],
    "roro_west_pass": [(-11800, 5800), (-12600, 4600), (-13900, 4250), (-14800, 3500),
                       (-15800, 4600), (-16800, 4200)],
    "west_coast": [(-16800, 4200), (-17200, 2400), (-18100, 1000), (-18300, -2000),
                   (-18400, -6000), (-17700, -10000), (-15900, -13200), (-14000, -14900),
                   (-12400, -14900)],
    "roro_north": [(-11800, 5800), (-10300, 6600), (-9700, 8200), (-9100, 9900),
                   (-7600, 10650), (-6200, 11000), (-6300, 12600), (-5500, 14000),
                   (-4600, 13660), (-4020, 13570), (-3630, 13020), (-3110, 12500),
                   (-2620, 12400), (-2000, 12740)],
    "hq_gatehouse": [(-2000, 12740), (-1700, 11800), (-1600, 10400)],
    "citadel_road": [(-2000, 12740), (-1360, 12820), (-1000, 14200), (-1400, 15600), (-2400, 16600),
                     (-3300, 17300), (-4400, 17400)],
    "t4_south_spur": [(-1000, 14200), (-2000, 14200), (-2800, 14200, 448.0), (-3600, 13960, 512.0)],
    "t4_citadel_spur": [(-4400, 17400), (-4640, 16600), (-4640, 15820, 720.0)],
    "t3_se_spur": [(-11800, 5800), (-11460, 5100), (-11460, 4390), (-12080, 4440, 324.0)],
    "t3_west_spur": [(-15800, 4600), (-15500, 5150), (-15280, 5600, 324.0)],
    "north_shore_east": [(-2000, 12740), (-1360, 12820), (0, 12900), (2500, 12300), (5000, 12100),
                         (6600, 13400), (7400, 14500), (8600, 14800), (9800, 15200)],
    "signal_landing": [(1400, 11320), (1330, 12580)],
    "hospital_landing": [(8600, 13900), (8000, 14100), (7440, 14500)],
    "hospital_depot": [(9800, 15200), (11580, 15120), (11780, 15880), (12000, 16300), (13200, 16800), (14400, 17400),
                       (15200, 17800)],
}
ROAD_HALF_WIDTH = 120.0
ROAD_MAX_GRADE = 0.13
# Short service tracks whose contract end heights force a steeper grade.
ROAD_GRADE_OVERRIDE = {
    "hospital_depot": 0.18,
    "t4_south_spur": 0.20,
    "t4_citadel_spur": 0.16,
    "t3_se_spur": 0.20,
    "t3_west_spur": 0.18,
}

# --------------------------------------------------------------------------------------------
# Tunnel overburden (interior sections, portals excluded): ([(x, y)], floor_z, min_z, half_width)
# Guarantees >= +100 u solid hillside overburden above every buried tunnel ceiling so concrete
# shells never poke out of slopes and cutouts stay strictly 1-cell-deep behind portal headwalls.
# --------------------------------------------------------------------------------------------
TUNNELS = {
    "Tunnel 1: 100 m Comms Tunnel (South + Central + North galleries, roof +296, req >= +420)":
        ([(-4020, 968), (-4800, 968), (-4800, 2432), (-5840, 2432)], 128.0, 420.0, 220),
    "Tunnel 2: Aircraft Cavern + East Diesel Vault (roof +304..+324, req >= +460)":
        ([(-9200, -13660), (-9200, -13220), (-7540, -13220)], 160.0, 460.0, 260),
    "Tunnel 2b: SW Apron Flank Drift (roof +240, req >= +360)":
        ([(-9800, -13820), (-9620, -13820), (-9800, -13600), (-9200, -13600)], 72.0, 360.0, 260),
    "Tunnel 3: Roro Underground HQ Main E-W (roof +536, req >= +660)":
        ([(-14680, 5600), (-13400, 5600), (-12940, 5600)], 384.0, 660.0, 220),
    "Tunnel 3b: Roro Underground HQ SE Flank (roof +536, req >= +660)":
        ([(-13400, 5400), (-13400, 4440), (-12660, 4440)], 384.0, 660.0, 200),
    "Tunnel 4: Hilltop Bunker + Citadel Stairs (roof +680..+880, req >= +960)":
        ([(-3600, 14620), (-3600, 15820), (-4120, 15820)], 512.0, 960.0, 220),
}

# Steep basalt rock embankment immediately south of the Nenengua climb road so the 7 roadside
# shelter caves (Tunnel 5) embed cleanly into a solid hillside rock cut while keeping the road shoulder clear.
NENENGUA_CAVE_BANK = ([(11500, -2500, 880.0), (12860, -2080, 1060.0), (14200, -1660, 1230.0)], 110.0)

# Kuchua causeway corridor and the bay-mouth boom channel / east sandbar.
CAUSEWAY = dict(x=-1600, y0=1800, y1=9800, half_width=184, floor=-192)

# Enterable buildings, pillboxes, and bridge approach zones that must remain 100% free of GPU grass
# and mangrove encroachment: (cx, cy, half_x, half_y) in world Quake units.
BUILDING_CLEAR_BOXES = [
    # Seaplane Base HQ & Hangar
    (-11600, -16200, 250, 340),
    (-6800, -16200, 440, 220),
    # Dublon Town buildings (5 shop houses, municipal school, church, warehouse)
    *((shop.x, shop.y, 220, 190) for shop in SHOPS),
    (0, -4600, 380, 210),
    (3000, -4800, 320, 210),
    (3600, -5220, 440, 220),
    # Maintenance shelters and yard structures
    (520, -6110, 160, 100), (3480, -6120, 115, 88),
    (1940, -3860, 114, 82), (490, -5060, 96, 96), (6200, -1918, 112, 112),
    # 1928 Chuuk Civil Hospital & Truk Shinto Shrine
    (6200, -1600, 440, 240),
    (9200, -2800, 210, 180),
    # Comms Ridge Admin Bunker & Roro HQ Compound
    (-1000, 1280, 350, 250),
    (-11800, 6360, 220, 190),
    (-11150, 5800, 220, 440),
    # 4th Fleet Naval HQ & Axis Citadel Command Block
    (-2000, 13200, 480, 280),
    (-4400, 18000, 350, 250),
    # 4th Fleet Naval Hospital (3 Ward Pavilions)
    (9800, 15650, 570, 260),
    (10950, 15650, 570, 260),
    (10400, 14650, 570, 260),
]
CAUSEWAY_CLEAR = (-1600, 5850, 372, 4580)
WATERFRONT_CLEAR_BOXES = [
    CAUSEWAY_CLEAR,  # include shoulders and the moving span
    (-6800, 5200, 360, 960),
    (5200, 6400, 360, 960),
    # Fixed wharves, ladder landings and bank connections.
    (-8600, -18700, 228, 1220), (-4600, -17900, 264, 1030), (-3600, -17600, 228, 830),
    (-3600, -11000, 244, 930), (-18200, 4200, 830, 228), (1400, 9800, 260, 930),
    (-4600, 12600, 280, 1090), (8600, 12840, 236, 1130),
    (1400, 10840, 245, 440), (-3600, -9830, 216, 500),
    (-4630, -17060, 1130, 244), (-17200, 4200, 386, 186),
]

# Foot traffic, yards, and loading bays use the same paths for the splat and vegetation masks.
# Each tuple gives the half-width and the approach, ending at the actual threshold.
PATHS = [
    (53, [(0, -4900), (0, -4740)]),
    # Foot traffic fans out from the square, then turns into each shop.
    *((width, [start, shop.point(bend, -230), shop.point(-16, -112)])
      for shop, (width, start, bend) in zip(SHOPS, (
          (54, (675, -4790), 0), (45, (1400, -4600), -36),
          (57, (2060, -4750), -62), (46, (800, -4790), -18),
          (52, (2200, -4760), 12)), strict=True)),
    # The rear steps are off-centre. Laundry, shed and delivery trails are narrower.
    *((32, [shop.point(-80, 124), shop.point(-80, 192), end])
      for shop, end in zip(SHOPS, ((370, -4160), (1590, -3770), (1960, -3920),
                                   (756, -5360), (2200, -5330)), strict=True)),
    (100, [(2450, -4720), (2700, -4800), (2750, -4800)]),
    (98, [(3080, -5210), (3220, -5220)]),
    (78, [(2490, -4800), (2630, -5180), (3080, -5210)]),
    (90, [(2850, -5200), (3020, -5560)]),
    (76, [(140, -4900), (130, -5400), (400, -5670)]),
    (70, [(6200, -2300), (6200, -1760)]),
    (128, [(8790, -2800), (8950, -2800), (9050, -2800)]),
    (44, [(7140, -2290), (7590, -2540), (8000, -2800)]),
    (88, [(8000, -2800), (9110, -2800)]),
    (78, [(-2000, 12740), (-2000, 12980)]),
    (54, [(10050, 15200), (10050, 15470)]),
    (54, [(11200, 15200), (11200, 15470)]),
    (50, [(10100, 15200), (10100, 14840)]),
    (58, [(-11800, 5800), (-11800, 6240)]),
    (63, [(-4400, 17400), (-4440, 17820)]),
    (47, [(-6800, 4130), (-6800, 4620)]),
    (47, [(-6800, 5760), (-6800, 6220)]),
    (45, [(5200, 5530), (5200, 5810)]),
    (45, [(5200, 6980), (5200, 7380)]),
]


def path_edge(xs, ys):
    edge = np.full(xs.shape, np.inf)
    for width, points in PATHS:
        # Limit the distance calculations to a small rectangle around this path.
        xx, yy = zip(*points)
        margin = width + 180
        region = (xs >= min(xx) - margin) & (xs <= max(xx) + margin) & \
                 (ys >= min(yy) - margin) & (ys <= max(yy) + margin)
        if region.any():
            dist, _ = poly_dist(xs[region], ys[region], points)
            edge[region] = np.minimum(edge[region], dist - width)
    return edge


BOOM_CHANNEL = dict(path=[(10500, 3450), (13000, 3450), (17000, 3450), (21500, 3500)],
                    half_width=750, floor=-224)
E_SANDBAR = dict(path=[(5200, 1500), (5200, 10500)], half_width=260, crest=-16,
                 gap=(6080, 6720))


# --------------------------------------------------------------------------------------------
# Helpers
# --------------------------------------------------------------------------------------------
def to_px(x, y, step, origin=WORLD_MIN):
    return (x - origin) / step, (y - origin) / step


def raster_polys(polys, res, step):
    img = Image.new("L", (res, res), 0)
    dr = ImageDraw.Draw(img)
    for poly in polys:
        dr.polygon([to_px(x, y, step) for x, y in poly], fill=255)
    return np.asarray(img) > 127


def seg_dist(xs, ys, a, b):
    ax, ay = a
    bx, by = b
    dx, dy = bx - ax, by - ay
    l2 = dx * dx + dy * dy
    t = np.clip(((xs - ax) * dx + (ys - ay) * dy) / max(l2, 1e-9), 0.0, 1.0)
    px, py = ax + t * dx, ay + t * dy
    return np.hypot(xs - px, ys - py), t


def poly_dist(xs, ys, pts):
    """Distance to a polyline and the arclength position of the closest point."""
    best = np.full(np.shape(xs), np.inf)
    best_s = np.zeros(np.shape(xs))
    s0 = 0.0
    for a, b in zip(pts[:-1], pts[1:]):
        d, t = seg_dist(xs, ys, a[:2], b[:2])
        seg_len = math.hypot(b[0] - a[0], b[1] - a[1])
        m = d < best
        best = np.where(m, d, best)
        best_s = np.where(m, s0 + t * seg_len, best_s)
        s0 += seg_len
    return best, best_s


def bilinear(field, x, y):
    c = (x - WORLD_MIN) / H
    r = (y - WORLD_MIN) / H
    return float(ndimage.map_coordinates(field, [[r], [c]], order=1, mode="nearest")[0])


def pad_mask_and_target(p, xs, ys, ring=0.0):
    """Boolean mask of a pad (grown by `ring`) and its target heights."""
    if p["kind"] in ("circle",) or (p["kind"] == "plane" and "r" in p):
        cx, cy = p["c"]
        m = np.hypot(xs - cx, ys - cy) <= p["r"] + ring
    else:
        x0, x1, y0, y1 = p["rect"]
        m = (xs >= x0 - ring) & (xs <= x1 + ring) & (ys >= y0 - ring) & (ys <= y1 + ring)
    if p["kind"] == "plane":
        axis, a0, z0, a1, z1 = p["grad"]
        coord = xs if axis == "x" else ys
        t = np.clip((coord - a0) / (a1 - a0), 0.0, 1.0)
        tgt = z0 + (z1 - z0) * t
    else:
        tgt = np.full(np.shape(xs), float(p["z"]))
    return m, tgt


# --------------------------------------------------------------------------------------------
# 1. Coastline signed distance field
# --------------------------------------------------------------------------------------------
def build_sdf():
    land = raster_polys([ISLAND, W_SPIT_SOUTH, W_SPIT_NORTH], SDF_RES, SDF_STEP)
    din = ndimage.distance_transform_edt(land) * SDF_STEP
    dout = ndimage.distance_transform_edt(~land) * SDF_STEP
    sdf_hi = din - dout
    # Sample onto the 64 u master grid (every 4th 16 u pixel).
    sdf = sdf_hi[::4, ::4].copy()
    # Natural coastline wobble, suppressed near POIs (where pads/quays define the shore).
    protect = np.zeros_like(sdf)
    for p in PADS:
        cx, cy = p["c"] if "c" in p else (
            (p["rect"][0] + p["rect"][1]) / 2, (p["rect"][2] + p["rect"][3]) / 2)
        rad = p.get("r", 0.5 * max(p["rect"][1] - p["rect"][0], p["rect"][3] - p["rect"][2])
                    if "rect" in p else 0)
        protect = np.maximum(protect, 1.0 - smoothstep(rad + 500, rad + 1700,
                                                       np.hypot(GX - cx, GY - cy)))
    wob = fbm(GX, GY, [(3400, 520), (1300, 230), (520, 80), (220, 26)], seed=11)
    sdf = sdf + wob * (1.0 - protect) * smoothstep(-2500, 0, -np.abs(sdf))
    return sdf, sdf_hi


def zone_field(zones, xs, ys):
    out = np.zeros(np.shape(xs))
    for zx, zy, zr, s in zones:
        out = np.maximum(out, s * (1.0 - smoothstep(zr * 0.45, zr, np.hypot(xs - zx, ys - zy))))
    return out


# --------------------------------------------------------------------------------------------
# 2. Base terrain
# --------------------------------------------------------------------------------------------
def soft_max(fields, k=120.0):
    """Polynomial smooth maximum (exact max when features are > k apart)."""
    out = fields[0]
    for f in fields[1:]:
        hh = np.clip(0.5 + 0.5 * (f - out) / k, 0.0, 1.0)
        out = lerp(out, f, hh) + k * hh * (1.0 - hh)
    return out


PEAKS = [("Mt. Tonomwan", -12800, -4400, 2800.0), ("Mt. Tonofefan", -12200, 9200, 2400.0)]


def build_relief():
    # Domain warp so cones/ridges read as eroded volcanic massifs, not geometric pyramids.
    near_peak = np.zeros_like(GX)
    for _, px, py, _ in PEAKS:
        near_peak = np.maximum(near_peak, 1.0 - smoothstep(600, 2600, np.hypot(GX - px, GY - py)))
    wamp = 1.0 - near_peak
    WX = GX + wamp * fbm(GX, GY, [(4200, 620.0), (1500, 260.0), (600, 90.0)], 13)
    WY = GY + wamp * fbm(GX, GY, [(4200, 620.0), (1500, 260.0), (600, 90.0)], 17)
    feats = [np.zeros_like(GX)]
    for cx, cy, peak, rad, pw in CONES:
        r = np.hypot(WX - cx, WY - cy)
        feats.append(peak * np.clip(1.0 - r / rad, 0, 1) ** pw)
    for pts, hw, pw in RIDGES:
        best = np.zeros_like(GX)
        for a, b in zip(pts[:-1], pts[1:]):
            d, t = seg_dist(WX, WY, a[:2], b[:2])
            hh = lerp(a[2], b[2], t)
            best = np.maximum(best, hh * np.clip(1.0 - d / hw, 0, 1) ** pw)
        feats.append(best)
    R = np.maximum(soft_max(feats), 0.0)
    # Radial erosion gullies around each volcano (ridged noise in polar coordinates).
    gul = np.zeros_like(GX)
    for i, (_, px, py, _) in enumerate(PEAKS):
        ang = np.arctan2(GY - py, GX - px)
        rr = np.hypot(GX - px, GY - py)
        u = (np.cos(ang) * 9000.0)
        v = (np.sin(ang) * 9000.0)
        g = ridged(u + rr * 0.18, v + rr * 0.18, [(1400, 1.0), (700, 0.5)], seed=211 + i)
        gul += g * (1.0 - smoothstep(4000, 8500, rr)) * smoothstep(500, 1500, rr)
    rid = ridged(WX, WY, [(2200, 1.0), (1100, 0.55), (520, 0.3)], seed=23)
    R = R + (rid * 0.085 + gul * 0.11) * R * smoothstep(250, 1100, R)
    return ndimage.gaussian_filter(R, 1.1)


def normalize_peaks(hgt):
    """Rescale each volcano's upper massif so its summit hits the contract height."""
    for _, px, py, target in PEAKS:
        r = np.hypot(GX - px, GY - py)
        m = r < 1600
        top = float(hgt[m].max())
        b = 1300.0
        if top <= b:
            continue
        k = (target - b) / (top - b)
        w = 1.0 - smoothstep(4500, 7500, r)
        scaled = np.where(hgt > b, b + (hgt - b) * k, hgt)
        hgt = lerp(hgt, scaled, w)
    return hgt


def build_base(sdf):
    cliff = zone_field(CLIFFS, GX, GY)
    reef = np.clip(zone_field(REEF_ZONES, GX, GY) + 0.25 * fbm(GX, GY, [(3000, 1.0)], 31), 0, 1)
    R = build_relief()
    d = np.maximum(sdf, 0.0)
    rw = lerp(1700.0, 260.0, cliff)
    beach = lerp(40.0, 10.0, cliff) * smoothstep(0.0, lerp(520.0, 120.0, cliff), d)
    inland = 90.0 * smoothstep(300.0, 3200.0, d) + 30.0 * fbm(GX, GY, [(2400, 1.0)], 41)
    detail = fbm(GX, GY, [(1500, 26.0), (700, 13.0), (300, 5.0)], 43)
    land = beach + (R + np.maximum(inland, 0) + detail * smoothstep(0, 700, d)) \
        * smoothstep(0.0, rw, d)

    # ----- sea -----
    do = np.maximum(-sdf, 0.0)
    reef_depth = 30.0 + 14.0 * fbm(GX, GY, [(1800, 1.0)], 53)
    sw = 250.0 + 1700.0 * reef
    outer = -(reef_depth * smoothstep(0.0, 160.0, do)
              + (300.0 - reef_depth) * smoothstep(sw, sw + 3000.0, do))
    outer += fbm(GX, GY, [(1200, 8.0), (400, 4.0)], 59) * smoothstep(0, 200, do)
    # reef shoals
    for k, (sx, sy, sr, crest) in enumerate(SHOALS):
        wx = 0.45 * sr * noise(GX, GY, sr * 0.7, 300 + k)
        wy = 0.45 * sr * noise(GX, GY, sr * 0.7, 400 + k)
        r = np.hypot(GX - sx + wx, (GY - sy + wy) * 1.35) / sr
        bump = crest - 300.0 * r ** 2 + 10.0 * noise(GX, GY, 300, 61)
        outer = np.maximum(outer, np.where(r < 1.2, bump, -1e9))
    bay = -(192.0 * smoothstep(0.0, 520.0, do)) + fbm(GX, GY, [(900, 14.0)], 67)
    mang = -(40.0 * smoothstep(0.0, 220.0, do)) + fbm(GX, GY, [(500, 6.0)], 71)
    bay_m = ndimage.gaussian_filter(raster_polys([BAY_POLY], N, H).astype(float), 4.0)
    mang_m = ndimage.gaussian_filter(raster_polys([MANGROVE_POLY], N, H).astype(float), 3.0)
    sea = lerp(outer, bay, bay_m)
    sea = lerp(sea, mang, mang_m)
    sea = np.minimum(sea, -0.5 * smoothstep(0, 64, do))

    base = np.where(sdf >= 0.0, land, sea)
    return base, dict(cliff=cliff, reef=reef, bay_m=bay_m, mang_m=mang_m)


# --------------------------------------------------------------------------------------------
# 3. Roads: graded longitudinal profiles
# --------------------------------------------------------------------------------------------
def pad_target_at(x, y):
    """Target of the highest-priority pad covering (x, y), or None."""
    val = None
    for p in PADS:
        if p["group"] == "sea":
            continue
        m, t = pad_mask_and_target(p, np.array([x]), np.array([y]))
        if m[0]:
            val = float(t[0])
    return val


def road_profile(pts, base, max_grade=ROAD_MAX_GRADE, junctions=()):
    """Graded road profile. `junctions` = [(x, y, z), ...] from earlier roads: any sample of
    this road within 160 u of one is pinned to it so intersecting roads meet flush."""
    dense = []
    pins = []
    s = 0.0
    for i, (a, b) in enumerate(zip(pts[:-1], pts[1:])):
        seg = math.hypot(b[0] - a[0], b[1] - a[1])
        n = max(1, int(seg // 32))
        for k in range(n):
            t = k / n
            dense.append((lerp(a[0], b[0], t), lerp(a[1], b[1], t), s + t * seg))
        if len(a) > 2:
            pins.append((len(dense) - n, a[2]))
        s += seg
    last = pts[-1]
    dense.append((last[0], last[1], s))
    if len(last) > 2:
        pins.append((len(dense) - 1, last[2]))
    xs = np.array([p[0] for p in dense])
    ys = np.array([p[1] for p in dense])
    ss = np.array([p[2] for p in dense])
    c = (xs - WORLD_MIN) / H
    r = (ys - WORLD_MIN) / H
    z = ndimage.map_coordinates(base, [r, c], order=1)
    z = ndimage.gaussian_filter1d(z, 14.0, mode="nearest")
    z = np.maximum(z, 40.0)
    fixed = np.zeros(len(z), bool)
    zf = np.zeros(len(z))
    for i in range(len(z)):
        t = pad_target_at(xs[i], ys[i])
        if t is not None:
            fixed[i] = True
            zf[i] = t
    for idx, pz in pins:
        fixed[idx] = True
        zf[idx] = pz
    if len(junctions):
        jx, jy, jz = (np.array(v) for v in zip(*junctions))
        for i in (0, len(z) - 1):
            dd = np.hypot(jx - xs[i], jy - ys[i])
            k = int(np.argmin(dd))
            if dd[k] < 160.0 and not fixed[i]:
                fixed[i] = True
                zf[i] = jz[k]
    # Blend the free profile toward pins (linear correction between fixed points, decaying
    # to zero toward free road ends).
    if fixed.any():
        fi = np.where(fixed)[0]
        off = zf[fi] - z[fi]
        if not fixed[0]:
            fi = np.concatenate([[0], fi])
            off = np.concatenate([[0.0], off])
        if not fixed[-1]:
            fi = np.concatenate([fi, [len(z) - 1]])
            off = np.concatenate([off, [0.0]])
        corr = np.interp(np.arange(len(z)), fi, off)
        z = z + corr
        z[fixed] = zf[fixed]
    # Grade limiting (pins stay fixed).
    ds = np.diff(ss)
    for _ in range(60):
        for i in range(1, len(z)):
            if not fixed[i]:
                lim = max_grade * ds[i - 1]
                z[i] = np.clip(z[i], z[i - 1] - lim, z[i - 1] + lim)
        for i in range(len(z) - 2, -1, -1):
            if not fixed[i]:
                lim = max_grade * ds[i]
                z[i] = np.clip(z[i], z[i + 1] - lim, z[i + 1] + lim)
    grade = np.abs(np.diff(z)) / np.maximum(ds, 1e-6)
    gi = int(np.argmax(grade))
    if grade[gi] > max_grade + 0.01:
        print(f"    steep road step {grade[gi]:.3f} at ({xs[gi]:.0f},{ys[gi]:.0f}) "
              f"z {z[gi]:.0f}->{z[gi+1]:.0f}")
    return xs, ys, ss, z, float(grade.max())


# --------------------------------------------------------------------------------------------
# 4. Screened-Poisson constraint blending
# --------------------------------------------------------------------------------------------
def solve_correction(cmask, cval, length_samples=7.0):
    """D = cval on cmask; elsewhere (1 - L^2 lap) D = 0 (Neumann at map edges)."""
    a = length_samples ** 2
    n = N * N
    idx = np.arange(n).reshape(N, N)
    free = ~cmask.ravel()
    fidx = -np.ones(n, dtype=np.int64)
    fidx[free] = np.arange(free.sum())
    nf = int(free.sum())
    rows, cols, vals = [], [], []
    diag = np.ones(nf)
    rhs = np.zeros(nf)
    cv = np.where(cmask, cval, 0.0).ravel()
    for dr, dc in ((-1, 0), (1, 0), (0, -1), (0, 1)):
        src = idx[max(0, -dr):N - max(0, dr), max(0, -dc):N - max(0, dc)].ravel()
        dst = idx[max(0, dr):N + min(0, dr), max(0, dc):N + min(0, dc)].ravel()
        m = free[src]
        s, d = src[m], dst[m]
        diag[fidx[s]] += a
        dfree = free[d]
        rows.append(fidx[s[dfree]])
        cols.append(fidx[d[dfree]])
        vals.append(np.full(int(dfree.sum()), -a))
        np.add.at(rhs, fidx[s[~dfree]], a * cv[d[~dfree]])
    A = csr_matrix((np.concatenate(vals), (np.concatenate(rows), np.concatenate(cols))),
                   shape=(nf, nf)) + diags(diag)
    M = diags(1.0 / diag)
    try:
        sol, info = cg(A, rhs, rtol=1e-7, maxiter=4000, M=M)
    except TypeError:  # SciPy < 1.12
        sol, info = cg(A, rhs, tol=1e-7, maxiter=4000, M=M)
    if info != 0:
        print(f"  warning: CG did not fully converge (info={info})")
    out = cv.copy()
    out[free] = sol
    return out.reshape(N, N)


# --------------------------------------------------------------------------------------------
# Main build
# --------------------------------------------------------------------------------------------
def shape_tunnels(hgt):
    """Keep the entire roof under rock, including corners missed by the centreline paths."""
    # Outer brush footprints, snapped outwards to include every supporting grid vertex.
    for x0, y0, x1, y1, minimum in (
        (-9672, -13912, -8728, -12928, 460),  # aircraft cavern
        (-9984, -14088, -9672, -13576, 408),  # west passage
        (-8728, -13344, -7400, -13096, 460),  # diesel stairs
        (-13724, 5336, -13008, 5864, 660),    # Roro war room
        (-14880, 5480, -12840, 5720, 660),    # Roro side galleries
        (-13504, 4328, -13296, 5336, 660),
        (-13296, 4328, -12480, 4552, 660),
        (-4232, 15696, -3700, 15924, 1008),  # citadel stairwell
        (-3724, 15640, -3476, 15944, 820),
    ):
        cols = slice(math.floor((x0 - WORLD_MIN) / H), math.ceil((x1 - WORLD_MIN) / H) + 1)
        rows = slice(math.floor((y0 - WORLD_MIN) / H), math.ceil((y1 - WORLD_MIN) / H) + 1)
        roof = hgt[rows, cols]
        np.maximum(roof, minimum, out=roof)

    # Apply after pads and roads. The only row that climbs through the doorway is the
    # punched row. Leave a small step up onto the GLB slab instead of coincident surfaces.
    for portal in PORTALS:
        left, right = portal.span
        for lateral in range(left, right + 1, CELL):
            for depth in range(-2 * CELL, 3 * CELL, CELL):
                x, y = portal.xy(depth, lateral)
                i, j = int((y - WORLD_MIN) / H), int((x - WORLD_MIN) / H)
                if depth <= 0:
                    hgt[i, j] = portal.floor - 2
                else:
                    hgt[i, j] = max(hgt[i, j], portal.min_rim)


def build():
    print("[1/7] coastline SDF")
    sdf, sdf_hi = build_sdf()
    print("[2/7] base relief, coast and seabed")
    base, aux = build_base(sdf)

    print("[3/7] roads + constraints")
    cmask = np.zeros((N, N), bool)
    cval = np.zeros((N, N))

    def put(m, tgt):
        cmask[m] = True
        cval[m] = tgt[m] if np.ndim(tgt) else tgt

    # boom channel & sandbar & causeway (seabed shaping)
    d, _ = poly_dist(GX, GY, BOOM_CHANNEL["path"])
    put(d <= BOOM_CHANNEL["half_width"], np.full((N, N), float(BOOM_CHANNEL["floor"])))
    d, s = poly_dist(GX, GY, E_SANDBAR["path"])
    sb = (d <= E_SANDBAR["half_width"]) & ~((GY > E_SANDBAR["gap"][0] - 64) &
                                            (GY < E_SANDBAR["gap"][1] + 64))
    put(sb & (sdf < 0), np.full((N, N), float(E_SANDBAR["crest"])))
    cw = CAUSEWAY
    m = (np.abs(GX - cw["x"]) <= cw["half_width"] + 64) & (GY > cw["y0"] + 1100) & \
        (GY < cw["y1"] - 800) & (sdf < 0)
    put(m, np.full((N, N), float(cw["floor"])))

    # tunnel overburden (>= constraints, evaluated on the base)
    for name, (pts, floor, req, hw) in TUNNELS.items():
        d, _ = poly_dist(GX, GY, pts)
        m = d <= hw
        put(m, np.maximum(base, req + 48.0))

    # Nenengua roadside basalt cliff embankment for Tunnel 5 shelter caves (before roads so the
    # roadbed stays smooth while a solid rock bank rises cleanly along its South shoulder)
    bank_pts, bank_hw = NENENGUA_CAVE_BANK
    bank_xy = [(p[0], p[1]) for p in bank_pts]
    bd, bs = poly_dist(GX, GY, bank_xy)
    b_lens = [0.0]
    for a, b in zip(bank_xy[:-1], bank_xy[1:]):
        b_lens.append(b_lens[-1] + math.hypot(b[0] - a[0], b[1] - a[1]))
    bank_z = np.interp(bs, b_lens, [p[2] for p in bank_pts])
    bm = bd <= bank_hw
    put(bm, np.maximum(base, bank_z))

    # roads
    road_info = {}
    road_dist = np.full((N, N), np.inf)
    road_z = np.zeros((N, N))
    junctions = []
    for name, pts in ROADS.items():
        xs, ys, ss, zp, gmax = road_profile(pts, base, ROAD_GRADE_OVERRIDE.get(name,
                                                                               ROAD_MAX_GRADE),
                                            junctions)
        junctions.extend(zip(xs[::2], ys[::2], zp[::2]))
        road_info[name] = dict(points=[list(p[:2]) for p in pts], max_grade=round(gmax, 3),
                               length=round(float(ss[-1]), 1))
        d, s = poly_dist(GX, GY, pts)
        zz = np.interp(s, ss, zp)
        m = d < road_dist
        road_dist = np.where(m, d, road_dist)
        road_z = np.where(m, zz, road_z)
    rm = road_dist <= ROAD_HALF_WIDTH
    put(rm, road_z)

    # pads (later entries overwrite)
    for p in PADS:
        m, t = pad_mask_and_target(p, GX, GY, ring=PAD_RING)
        put(m, t)

    print("[4/7] screened-Poisson blend")
    D = solve_correction(cmask, cval - base, length_samples=7.0)
    hgt = normalize_peaks(base + D)

    # Hard-set pads in priority order (exact flatness), then clamp.
    for p in PADS:
        m, t = pad_mask_and_target(p, GX, GY, ring=PAD_RING)
        hgt[m] = t[m]
    # Broad, shallow drains off the airstrip shoulders. Keep the pad walkable and
    # pitch runoff towards the coast without carving hard steps into the rolling lane.
    dy = np.abs(np.abs(GY + 5736) - 310)
    hgt -= 1.9 * (1 - smoothstep(14, 87, dy)) * (1 - smoothstep(1000, 1260, np.abs(GX - 1920)))
    shape_tunnels(hgt)
    # Island must not emerge outside the land box; perimeter stays deep.
    x0, x1, y0, y1 = LAND_BOX
    outside = (GX < x0) | (GX > x1) | (GY < y0) | (GY > y1)
    hgt = np.where(outside, np.minimum(hgt, -40.0), hgt)
    hgt = np.clip(hgt, MIN_Z, MAX_Z)
    return hgt, sdf, sdf_hi, aux, road_info, road_dist


def quantize(h):
    return np.round((h - MIN_Z) / (MAX_Z - MIN_Z) * 65535.0).clip(0, 65535).astype(np.uint16)


def dequantize(q):
    return MIN_Z + q.astype(np.float64) / 65535.0 * (MAX_Z - MIN_Z)


# --------------------------------------------------------------------------------------------
# Verification
# --------------------------------------------------------------------------------------------
def verify(hq, road_info):
    report = dict(
        map="dublonisland",
        generator="maps/dublonisland/scripts/generate_terrain.py",
        height_range=dict(min_z=MIN_Z, max_z=MAX_Z, sea_level_uint16=int(quantize(np.array(0.0)))),
        grid=dict(tiles="4x4", tile_res=TILE_RES, spacing=H, master_res=N),
        sites=[], tunnels=[], roads=road_info, peaks=[], checks={},
    )
    owner = -np.ones((N, N), int)
    for i, p in enumerate(PADS):
        m, _ = pad_mask_and_target(p, GX, GY, ring=PAD_RING)
        owner[m] = i
    for i, p in enumerate(PADS):
        m0, t = pad_mask_and_target(p, GX, GY, ring=0.0)
        m = m0 & (owner == i)
        over = sorted({PADS[k]["name"] for k in np.unique(owner[m0 & (owner != i)]) if k >= 0})
        dev = float(np.abs(hq[m] - t[m]).max()) if m.any() else None
        if "c" in p:
            cx, cy = p["c"]
        else:
            cx, cy = (p["rect"][0] + p["rect"][1]) / 2, (p["rect"][2] + p["rect"][3]) / 2
        entry = dict(name=p["name"], center=[cx, cy], sampled_z=round(bilinear(hq, cx, cy), 2),
                     target_z=p["z"] if p["z"] is not None else p["spec"].get("z"),
                     max_abs_dev_over_pad=round(dev, 3) if dev is not None else None,
                     flat_ok=(dev is not None and dev <= 2.0), contract=p["spec"])
        if over:
            entry["shares_edge_with"] = over
        if p["kind"] == "plane":
            axis, a0, z0, a1, z1 = p["grad"]
            entry["gradient"] = dict(axis=axis, start=[a0, z0], end=[a1, z1])
            ex = (a0, cy) if axis == "x" else (cx, a0)
            ey = (a1, cy) if axis == "x" else (cx, a1)
            entry["sampled_gradient_ends"] = [round(bilinear(hq, *ex), 2),
                                              round(bilinear(hq, *ey), 2)]
        if p["adj"]:
            entry["adjustment"] = p["adj"]
        report["sites"].append(entry)

    extra = [
        ("Oil tank inferno objective", (-6000, -9600), 192),
        ("Fire-Control (AA battery)", (15900, -1000), 1280),
        ("Tunnel 1 Generator Hall surface (overburden >= 448)", (-4800, 1900), ">=448"),
        ("Tunnel 3 Roro Underground HQ surface (overburden >= 768)", (-13400, 5600), ">=768"),
        ("Tunnel 4 bunker chamber surface (overburden >= 832)", (-3600, 15000), ">=832"),
        ("Tunnel 2 south ridge at Y=-12800", (-9200, -12800), ">=480"),
        ("Tunnel 5 road start", (11600, -2200), 700),
        ("Tunnel 5 road end", (14200, -1400), 1050),
        ("Shrine stair base", (8000, -2800), 240),
        ("Anti-Boat Boom Channel (relocated, bay mouth)", (14000, 3450), -224),
        ("Anti-Boat Boom Channel (contract coordinate)", (7800, -2800), -224),
        ("Kuchua causeway centre span (bay floor)", (-1600, 5800), -192),
        ("Kuchua causeway south head (graded approach, pinned)", (-1600, 2150), 80),
        ("Kuchua causeway north head", (-1600, 9800), 80),
        ("Mwanon Bay basin sample W", (-4000, 6000), "-256..-128"),
        ("Mwanon Bay basin sample E", (9000, 6000), "-256..-128"),
        ("Mangrove lagoon sample", (-8000, 7000), -40),
        ("E sandbar crest sample", (5200, 4000), -16),
    ]
    report["probes"] = [dict(name=n, xy=list(xy), target=t, sampled_z=round(bilinear(hq, *xy), 2))
                        for n, xy, t in extra]

    for name, (pts, floor, req, hw) in TUNNELS.items():
        d, _ = poly_dist(GX, GY, pts)
        m = d <= hw * 0.6
        mn = float(hq[m].min())
        report["tunnels"].append(dict(name=name, floor_z=floor, required_surface_z=req,
                                      min_surface_z_over_interior=round(mn, 1),
                                      min_overburden_u=round(mn - floor, 1),
                                      overburden_ok=mn >= req))
    for nm, (x, y) in {"Mt. Tonomwan": (-12800, -4400), "Mt. Tonofefan": (-12200, 9200)}.items():
        r = np.hypot(GX - x, GY - y) < 1600
        i = np.argmax(np.where(r, hq, -1e9))
        report["peaks"].append(dict(name=nm, contract_xy=[x, y], max_z_within_1600u=round(
            float(hq.ravel()[i]), 1), at=[float(GX.ravel()[i]), float(GY.ravel()[i])]))

    x0, x1, y0, y1 = LAND_BOX
    outside = (GX < x0) | (GX > x1) | (GY < y0) | (GY > y1)
    edge = np.concatenate([hq[0], hq[-1], hq[:, 0], hq[:, -1]])
    report["checks"] = dict(
        land_cells_outside_island_box=int(((hq > 0) & outside).sum()),
        perimeter_edge_z_range=[round(float(edge.min()), 1), round(float(edge.max()), 1)],
        global_z_range=[round(float(hq.min()), 1), round(float(hq.max()), 1)],
        pads_all_flat_within_2u=all(s["flat_ok"] for s in report["sites"]),
    )
    return report


# --------------------------------------------------------------------------------------------
# Splat masks & grass mask
# --------------------------------------------------------------------------------------------
def sample_grid(field, xs, ys, order=1):
    return ndimage.map_coordinates(field, [(ys - WORLD_MIN) / H, (xs - WORLD_MIN) / H],
                                   order=order, mode="nearest")


def slope_deg(hq):
    gy, gx = np.gradient(hq, H)
    return np.degrees(np.arctan(np.hypot(gx, gy)))


def material_fields(xs, ys, hq, slope, sdf_hi, aux_cliff, road_dist_fn, mang_m):
    """Per-texel (R, G, B, A) float weights before normalization."""
    z = sample_grid(hq, xs, ys)
    sl = sample_grid(slope, xs, ys)
    sd = ndimage.map_coordinates(sdf_hi, [(ys - WORLD_MIN) / SDF_STEP, (xs - WORLD_MIN) / SDF_STEP],
                                 order=1, mode="nearest")
    cliff = sample_grid(aux_cliff, xs, ys)
    mang = sample_grid(mang_m, xs, ys)
    n1 = fbm(xs, ys, [(900, 1.0), (300, 0.5), (110, 0.25)], 101)
    n2 = fbm(xs, ys, [(1400, 1.0), (450, 0.5)], 103)
    n3 = fbm(xs, ys, [(700, 1.0), (180, 0.4)], 107)

    rock = smoothstep(24.0, 32.0, sl + 4.0 * n1)
    rock = np.maximum(rock, smoothstep(1700, 2300, z + 250 * n2) * 0.8)  # bare volcanic summits
    rock = np.maximum(rock, cliff * smoothstep(-20, 60, z) * smoothstep(12, 22, sl))
    # beaches / shallow reef / seafloor
    beach = (1.0 - smoothstep(60.0, 130.0, z + 30 * n1)) * (1.0 - smoothstep(500, 1100, sd))
    beach = np.maximum(beach, 1.0 - smoothstep(-8.0, 24.0, z))  # everything underwater
    mud = np.zeros_like(z)
    # mangrove mudflats & bay rims
    bay_rim = (1.0 - smoothstep(30, 70, z)) * smoothstep(-90, -30, z)
    mud = np.maximum(mud, mang * smoothstep(-70, -30, z) * (1 - smoothstep(60, 110, z)))
    mud = np.maximum(mud, bay_rim * smoothstep(0.1, 0.6, sample_grid(aux_bay, xs, ys)) *
                     smoothstep(-0.2, 0.3, n3))
    # laterite patches on ridges / inland clearings
    mud = np.maximum(mud, 0.55 * smoothstep(0.35, 0.75, n2) * smoothstep(120, 200, z)
                     * (1 - rock))
    # deep seabed: mix basalt patches into sand for visual interest
    deep = 1.0 - smoothstep(-200, -120, z)
    rock = np.maximum(rock, deep * 0.45 * smoothstep(0.1, 0.6, n3))

    # roads (core + soft shoulders)
    rd = road_dist_fn(xs, ys)
    road = 1.0 - smoothstep(ROAD_HALF_WIDTH * 0.55, ROAD_HALF_WIDTH * 1.25, rd + 18 * n1)

    w = np.zeros(z.shape + (4,))
    w[..., 1] = 1.0  # jungle default
    w[..., 3] = np.maximum(w[..., 3], mud)
    w[..., 0] = np.maximum(w[..., 0], beach)
    w[..., 2] = np.maximum(w[..., 2], rock)
    # suppress jungle where other layers are strong
    w[..., 1] *= (1 - beach) * (1 - rock) * (1 - 0.85 * mud)

    # Broken fans of weathered stone and exposed soil below the steepest basalt.
    weathering = smoothstep(13, 31, sl) * smoothstep(32, 160, z) * smoothstep(-0.2, 0.7, n3)
    w[..., 2] += weathering * 0.5
    w[..., 3] += weathering * (0.22 + 0.10 * n2)
    w[..., 1] *= 1 - 0.5 * weathering

    # pad materials
    padmat = {"sand": 0, "jungle": 1, "rock": 2, "mud": 3}
    for p in PADS:
        if not p["splat"]:
            continue
        m, _ = pad_mask_and_target(p, xs, ys, ring=PAD_RING + 64)
        if not m.any():
            continue
        if "c" in p:
            dd = np.hypot(xs - p["c"][0], ys - p["c"][1]) - p.get("r", 0)
        else:
            x0, x1, y0, y1 = p["rect"]
            dd = np.maximum.reduce([x0 - xs, xs - x1, y0 - ys, ys - y1])
        k = (1.0 - smoothstep(-64, PAD_RING + 64, dd + 40 * n1)) * m
        ch = padmat[p["splat"]]
        # town: lanes of coral sand broken by jungle yards
        if p["name"].startswith("Dublon Town"):
            k = k * (0.55 + 0.45 * smoothstep(-0.1, 0.25, n3))
        if p["group"] == "sea":
            k = k * 0.6
        elif p["splat"] in ("mud", "sand") and not p["name"].startswith("Dublon Town"):
            # worn compounds: packed laterite/coral broken by grass and scattered rock
            k = k * (0.62 + 0.38 * smoothstep(-0.35, 0.35, n1))
        tgt = np.zeros_like(w)
        tgt[..., ch] = 1.0
        w = w * (1 - k[..., None]) + tgt * k[..., None]

    # roads last (laterite), not underwater
    road = road * smoothstep(-10, 20, z)
    tgt = np.zeros_like(w)
    tgt[..., 3] = 1.0
    w = w * (1 - road[..., None]) + tgt * road[..., None]
    paths = path_edge(xs, ys)
    worn = (1 - smoothstep(-12, 46, paths + n1 * 19)) * smoothstep(-8, 16, z) * (1 - road)
    w = w * (1 - worn[..., None]) + worn[..., None] * np.array([0.55, 0.02, 0.08, 0.35])

    # Roof runoff darkens the coral under the eaves. Along the sides,
    # damp soil collects against concrete, with patchy regrowth farther out.
    # Keep wear at the front and back steps continuous through both bands.
    for shop in SHOPS:
        near = (np.abs(xs - shop.x) < 284) & (np.abs(ys - shop.y) < 246)
        if not near.any():
            continue
        dx, dy = np.abs(xs[near] - shop.x), np.abs(ys[near] - shop.y)
        edge = np.maximum(dx - 160, dy - 128) + n2[near] * 13
        exposed = (1 - road[near]) * (1 - worn[near])
        wet = (1 - smoothstep(9, 54, np.abs(edge - 12))) * exposed
        bank = smoothstep(28, 60, edge) * (1 - smoothstep(60, 98, edge))
        bank *= exposed * smoothstep(-0.35, 0.32, n3[near]) * smoothstep(114, 178, dx)
        for weight, blend in ((wet, [0.16, 0.10, 0.17, 0.57]),
                              (bank, [0.18, 0.58, 0.06, 0.18])):
            w[near] += weight[:, None] * (np.array(blend) - w[near])

    # The strip is packed coral on the town pad. Broad shoulders, broken tyre marks,
    # and dark wet swales fade into grass with no raised slab or physical wheel ruts.
    x = xs - 1920
    y = ys + 5736
    edge = np.maximum(np.abs(x) - 1664, np.abs(y) - 224) + 32 * n3 + 13 * n1
    strip = 1 - smoothstep(-50, 74, edge)
    track = 1 - smoothstep(6, 34, np.abs(np.abs(y + 12 * n1) - 63))
    pool = smoothstep(0.18, 0.60, n1) * smoothstep(95, 163, np.abs(y))
    soil = np.clip(0.14 + 0.11 * n2 + track * (0.32 + 0.13 * n3) + 0.58 * pool, 0.05, 0.87)
    packed = np.stack([0.94 - soil, 0 * soil, np.full_like(soil, 0.06), soil], axis=-1)
    w = w * (1 - strip[..., None]) + packed * strip[..., None]
    # Mud and standing water collect along two drainage runs off the rolling surface.
    drains = (1 - smoothstep(10, 46, np.abs(np.abs(y) - 310 + n3 * 22))) * \
             (1 - smoothstep(1000, 1260, np.abs(x))) * (1 - worn)
    w = w * (1 - drains[..., None]) + drains[..., None] * np.array([0.05, 0.14, 0.09, 0.72])
    return w, dict(z=z, slope=sl, sd=sd, road=road, rd=rd, mud=mud, rock=rock, mang=mang,
                   paths=paths, strip_edge=edge)


def normalize_u8(w):
    w = np.clip(w, 0, None)
    s = w.sum(axis=-1, keepdims=True)
    s[s == 0] = 1.0
    q = np.floor(w / s * 255.0 + 0.5).astype(np.int32)
    diff = 255 - q.sum(axis=-1)
    am = np.argmax(w, axis=-1)
    np.put_along_axis(q, am[..., None], (np.take_along_axis(q, am[..., None], -1)
                                         + diff[..., None]), -1)
    return np.clip(q, 0, 255).astype(np.uint8)


aux_bay = None  # set in main()


def make_road_dist_fn(road_info):
    def fn(xs, ys):
        best = np.full(np.shape(xs), np.inf)
        for name, info in road_info.items():
            pts = info["points"]
            d, _ = poly_dist(xs, ys, pts)
            best = np.minimum(best, d)
        return best
    return fn


def write_splats(hq, slope, sdf_hi, aux, road_info):
    rdf = make_road_dist_fn(road_info)
    step = WORLD_SIZE / SPLAT_WORLD
    for row in range(TILES):
        for col in range(TILES):
            jj = np.arange(SPLAT_RES) + col * SPLAT_RES
            ii = np.arange(SPLAT_RES) + row * SPLAT_RES
            xs, ys = np.meshgrid(WORLD_MIN + (jj + 0.5) * step, WORLD_MIN + (ii + 0.5) * step)
            w, _ = material_fields(xs, ys, hq, slope, sdf_hi, aux["cliff"], rdf, aux["mang_m"])
            img = normalize_u8(w)
            idx = row * TILES + col
            Image.fromarray(img, "RGBA").save(SPLAT_DIR / f"splat_{idx}.png", optimize=True)
    print("  wrote 16 splats")


def write_grass_mask(hq, slope, sdf_hi, aux, road_info):
    rdf = make_road_dist_fn(road_info)
    ax = WORLD_MIN + np.arange(GRASS_RES) * (WORLD_SIZE / (GRASS_RES - 1))  # corner aligned
    xs, ys = np.meshgrid(ax, ax)
    w, f = material_fields(xs, ys, hq, slope, sdf_hi, aux["cliff"], rdf, aux["mang_m"])
    z, sl, sd, rd = f["z"], f["slope"], f["sd"], f["rd"]
    n = fbm(xs, ys, [(1100, 1.0), (350, 0.5)], 131)

    growth = smoothstep(4.0, 24.0, z)
    mang_zone = f["mang"] * smoothstep(-14.0, -6.0, z) * (1 - smoothstep(60, 90, z))
    bay_shore = sample_grid(aux["bay_m"], xs, ys) * smoothstep(-12, -4, z) * \
        (1 - smoothstep(40, 80, z))
    growth = np.maximum(growth, np.maximum(mang_zone, 0.8 * bay_shore))
    growth *= 1.0 - smoothstep(34.0, 44.0, sl)                  # no grass on cliffs
    growth *= smoothstep(ROAD_HALF_WIDTH * 0.7, ROAD_HALF_WIDTH * 1.15, rd)  # roads
    verge = np.zeros_like(z)
    for p in PADS:
        if not p["kill_grass"]:
            continue
        m, _ = pad_mask_and_target(p, xs, ys, ring=PAD_RING + 400)
        if not m.any():
            continue
        if "c" in p:
            dd = np.hypot(xs - p["c"][0], ys - p["c"][1]) - p.get("r", 0)
        else:
            x0, x1, y0, y1 = p["rect"]
            dd = np.maximum.reduce([x0 - xs, xs - x1, y0 - ys, ys - y1])
        if p["name"].startswith("Dublon Town"):
            kill = (1 - smoothstep(-200, 0, dd)) * (1 - smoothstep(0.05, 0.35, n))
        else:
            kill = 1 - smoothstep(0, 96, dd)
        growth *= 1 - kill * m
        verge = np.maximum(verge, m * smoothstep(0, 64, dd) * (1 - smoothstep(128, 380, dd)))
    growth *= 0.82 + 0.18 * smoothstep(-0.6, 0.6, n)
    # Zero out GPU grass inside every enterable building footprint & bridge approach so plants
    # never poke through interior floors or block constructible bridge heads.
    # The same goes for the floors of the set-dressing huts, dugouts and bunkers.
    for cx, cy, hx, hy in BUILDING_CLEAR_BOXES + WATERFRONT_CLEAR_BOXES + GRASS_CLEAR:
        dd_box = np.maximum(np.abs(xs - cx) - hx, np.abs(ys - cy) - hy)
        growth *= smoothstep(-16.0, 48.0, dd_box)
    growth *= smoothstep(-4, 60, f["paths"]) * smoothstep(-12, 68, f["strip_edge"])

    # Scatter is compiled independently of grass. Keep complete crowns off the route,
    # including the changing objective meshes that have no worldspawn footprint.
    blocked = (rd < ROAD_HALF_WIDTH + 120) | (f["paths"] < 130) | (f["strip_edge"] < 168)
    for cx, cy, hx, hy in BUILDING_CLEAR_BOXES + WATERFRONT_CLEAR_BOXES:
        blocked |= (np.abs(xs - cx) <= hx + 128) & (np.abs(ys - cy) <= hy + 128)
    Image.fromarray(blocked.astype(np.uint8) * 255).save(TERRAIN_DIR / "scatter_exclusion.png")
    # Leave space for flared wings, the approach slab and the widest grass cards.
    for portal in PORTALS:
        x0, y0, x1, y1 = portal.bounds(pad=2 * CELL)
        growth[(xs >= x0) & (xs <= x1) & (ys >= y0) & (ys <= y1)] = 0.0
    # verges: road shoulders, beach/jungle transition, pad edges
    verge = np.maximum(verge, smoothstep(ROAD_HALF_WIDTH, ROAD_HALF_WIDTH * 1.4, rd) *
                       (1 - smoothstep(ROAD_HALF_WIDTH * 1.6, ROAD_HALF_WIDTH * 3.2, rd)))
    verge = np.maximum(verge, smoothstep(40, 90, z) * (1 - smoothstep(120, 220, z)) *
                       (1 - smoothstep(300, 900, sd)))
    # moisture: shores, mangroves, mid hillsides, valleys
    moist = 0.35 + 0.45 * (1 - smoothstep(200, 2200, np.abs(sd)))
    moist = np.maximum(moist, 0.95 * np.maximum(f["mang"], 0.8 * bay_shore))
    moist += 0.25 * smoothstep(10, 22, sl) * (1 - smoothstep(26, 34, sl))
    moist -= 0.25 * smoothstep(1400, 2400, z)
    moist += 0.1 * n
    verge *= smoothstep(-4.0, 12.0, z)
    rgba = np.zeros(z.shape + (4,), np.uint8)
    rgba[..., 0] = np.clip(growth * 255, 0, 255).astype(np.uint8)
    rgba[..., 1] = np.clip(verge * 255, 0, 255).astype(np.uint8)
    rgba[..., 2] = np.clip(moist * 255, 0, 255).astype(np.uint8)
    rgba[..., 3] = 255
    Image.fromarray(rgba, "RGBA").save(SPLAT_DIR / "grass_mask.png", optimize=True)
    print("  wrote grass_mask.png")
    return rgba


def write_road_mask(road_info):
    """World-aligned 1024x1024 grayscale PNG road mask (`>= 128` = NAV_AREA_ROAD_VEHICLE).
    Covers all graded roads, the widened Kuchua Stone Causeway, and connected vehicle yards so
    bot drivers strongly prefer roads & bridges unless an off-road shortcut is huge."""
    rdf = make_road_dist_fn(road_info)
    ax = WORLD_MIN + np.arange(GRASS_RES) * (WORLD_SIZE / (GRASS_RES - 1))
    xs, ys = np.meshgrid(ax, ax)
    rd = rdf(xs, ys)
    mask = rd <= (ROAD_HALF_WIDTH + 64.0)
    # Kuchua Stone Causeway + Gatehouse bridgehead corridor
    mask |= (np.abs(xs - (-1600.0)) <= 220.0) & (ys >= 1800.0) & (ys <= 10700.0)
    # Major vehicle staging yards & aprons that feed directly into the road network
    for cx, cy, hx, hy in (
        (-8800, -16200, 2900, 1500),  # Seaplane Apron (Allies HQ motor pool)
        (-6400, -9600, 900, 900),     # Oil Tank Farm yard
        (1400, -4800, 1000, 700),     # Dublon Town center square
        (-11800, 5800, 700, 700),     # Roro HQ courtyard
        (-2000, 13200, 800, 600),     # 4th Fleet HQ courtyard
        (-4400, 17000, 1300, 900),    # Axis Citadel motor pool
        (10400, 15200, 900, 700),     # Naval Hospital courtyard
    ):
        mask |= (np.abs(xs - cx) <= hx) & (np.abs(ys - cy) <= hy)
    for cx, cy, hx, hy in BUILDING_CLEAR_BOXES:
        mask &= (np.abs(xs - cx) > hx) | (np.abs(ys - cy) > hy)
    img = (mask.astype(np.uint8) * 255)
    Image.fromarray(img, "L").save(TERRAIN_DIR / "road_mask.png", optimize=True)
    print(f"  wrote road_mask.png ({mask.mean()*100:.2f}% road coverage)")
    return img


# --------------------------------------------------------------------------------------------
# Preview
# --------------------------------------------------------------------------------------------
def write_preview(hq, report, road_info):
    scale = 2
    img_h = ndimage.zoom(hq, scale, order=1)
    res = img_h.shape[0]
    gy, gx = np.gradient(img_h, H / scale)
    # light from NW, 45 deg
    lx, ly, lz = -0.6, 0.55, 0.58
    nz = 1.0 / np.sqrt(gx * gx + gy * gy + 1)
    shade = np.clip((-gx * lx - gy * ly + lz) * nz, 0, 1)
    z = img_h
    col = np.zeros(z.shape + (3,))
    # sea
    t = np.clip(-z / 320.0, 0, 1)[..., None]
    sea = (1 - t) * np.array([0.42, 0.80, 0.80]) + t * np.array([0.05, 0.20, 0.42])
    # land ramp
    stops = [(0, (0.86, 0.82, 0.66)), (90, (0.50, 0.62, 0.32)), (500, (0.28, 0.46, 0.20)),
             (1300, (0.36, 0.38, 0.24)), (2000, (0.34, 0.30, 0.27)), (3000, (0.62, 0.60, 0.58))]
    land = np.zeros_like(col)
    zs = np.array([s[0] for s in stops], float)
    for ch in range(3):
        land[..., ch] = np.interp(z, zs, [s[1][ch] for s in stops])
    landm = (z > 0)[..., None]
    col = np.where(landm, land * (0.45 + 0.75 * shade[..., None]), sea * (0.85 + 0.2 * shade[..., None]))
    # contours every 256 u on land
    cont = (np.floor(z / 256.0) != np.floor(ndimage.shift(z, (1, 0), order=0) / 256.0)) & (z > 0)
    col[cont] *= 0.78
    shore = (z > 0) != (ndimage.shift(z, (1, 1), order=0) > 0)
    col[shore] = (1.0, 1.0, 1.0)
    img = Image.fromarray((np.clip(col, 0, 1) * 255).astype(np.uint8)[::-1], "RGB")  # north up
    dr = ImageDraw.Draw(img)
    try:
        font = ImageFont.load_default(size=13)
        fbig = ImageFont.load_default(size=18)
    except TypeError:
        font = fbig = ImageFont.load_default()

    def w2p(x, y):
        return ((x - WORLD_MIN) / WORLD_SIZE * (res - 1),
                (1 - (y - WORLD_MIN) / WORLD_SIZE) * (res - 1))

    # tile grid
    for k in range(TILES + 1):
        v = WORLD_MIN + k * 16384
        dr.line([w2p(v, WORLD_MIN), w2p(v, -WORLD_MIN)], fill=(255, 255, 255), width=1)
        dr.line([w2p(WORLD_MIN, v), w2p(-WORLD_MIN, v)], fill=(255, 255, 255), width=1)
    for r in range(TILES):
        for c in range(TILES):
            x, y = w2p(WORLD_MIN + c * 16384 + 400, WORLD_MIN + (r + 1) * 16384 - 400)
            dr.text((x, y), f"tile_{c}{r}  splat_{r*4+c}", fill=(255, 255, 255), font=font)
    # island box
    x0, x1, y0, y1 = LAND_BOX
    dr.rectangle([w2p(x0, y1), w2p(x1, y0)], outline=(255, 230, 0), width=1)
    # roads
    for info in road_info.values():
        dr.line([w2p(*p) for p in info["points"]], fill=(200, 90, 40), width=3)
    # tunnels
    for pts, *_ in TUNNELS.values():
        dr.line([w2p(*p) for p in pts], fill=(255, 0, 255), width=4)
    # pads
    for p in PADS:
        if "c" in p and "r" in p:
            cx, cy = p["c"]
            a = w2p(cx - p["r"], cy + p["r"])
            b = w2p(cx + p["r"], cy - p["r"])
            dr.ellipse([a, b], outline=(255, 40, 40), width=2)
        else:
            x0_, x1_, y0_, y1_ = p["rect"]
            dr.rectangle([w2p(x0_, y1_), w2p(x1_, y0_)], outline=(255, 40, 40), width=2)
    for s in report["sites"]:
        cx, cy = s["center"]
        px, py = w2p(cx, cy)
        dr.ellipse([px - 3, py - 3, px + 3, py + 3], fill=(255, 255, 0))
        label = s["name"].split(" (")[0]
        dr.text((px + 6, py - 7), f"{label} {s['sampled_z']:+.0f}", fill=(255, 255, 255),
                font=font, stroke_width=2, stroke_fill=(0, 0, 0))
    for pk in report["peaks"]:
        px, py = w2p(*pk["at"])
        dr.polygon([(px, py - 8), (px - 7, py + 6), (px + 7, py + 6)], fill=(255, 255, 255))
        dr.text((px + 9, py - 6), f"{pk['name']} {pk['max_z_within_1600u']:+.0f}",
                fill=(255, 255, 255), font=fbig, stroke_width=2, stroke_fill=(0, 0, 0))
    dr.text((20, 16), "Dublon Island - Phase 0 heightfield preview (north up, 64 u grid, "
            "contours 256 u, white = shoreline, red = flat pads, orange = graded roads, "
            "magenta = tunnel overburden)", fill=(255, 255, 255), font=fbig, stroke_width=2,
            stroke_fill=(0, 0, 0))
    img.save(TERRAIN_DIR / "preview_heightmap.png", optimize=True)
    print("  wrote preview_heightmap.png")


# --------------------------------------------------------------------------------------------
def main():
    global aux_bay
    TERRAIN_DIR.mkdir(parents=True, exist_ok=True)
    SPLAT_DIR.mkdir(parents=True, exist_ok=True)
    hgt, sdf, sdf_hi, aux, road_info, _ = build()
    aux_bay = aux["bay_m"]

    print("[5/7] heightfield tiles")
    q = quantize(hgt)
    hq = dequantize(q)
    for row in range(TILES):
        for col in range(TILES):
            t = q[row * 256: row * 256 + TILE_RES, col * 256: col * 256 + TILE_RES]
            assert t.shape == (TILE_RES, TILE_RES)
            Image.fromarray(t, "I;16").save(TERRAIN_DIR / f"tile_{col}{row}_height.png")
    # seam self-test: re-read tiles and compare shared borders
    seams = 0
    tiles = {(c, r): np.asarray(Image.open(TERRAIN_DIR / f"tile_{c}{r}_height.png"))
             for c in range(TILES) for r in range(TILES)}
    for (c, r), t in tiles.items():
        if c + 1 < TILES:
            seams += int((t[:, -1] != tiles[(c + 1, r)][:, 0]).sum())
        if r + 1 < TILES:
            seams += int((t[-1, :] != tiles[(c, r + 1)][0, :]).sum())
    print(f"  seam mismatches: {seams}")

    print("[6/7] verification report + preview")
    report = verify(hq, road_info)
    report["checks"]["tile_seam_mismatched_samples"] = seams
    slope = slope_deg(hq)
    report["checks"]["max_slope_deg"] = round(float(slope.max()), 1)
    report["boom_channel"] = dict(
        BOOM_CHANNEL,
        note="Contract centre (+7800,-2800) is 200 u from the shrine stair base "
             "(+8000,-2800,+240) and inside the civil-hospital/shrine hillside, so a -224 "
             "seabed cannot exist there. Implemented as the deep entry channel of Mwanon "
             "Bay's east mouth (Y +2700..+4200, X +10500 -> open East Sea), the only "
             "deep-water entry into the bay; the rest of the east side is Kuchua land.")
    (TERRAIN_DIR / "site_elevations.json").write_text(json.dumps(report, indent=2))
    write_preview(hq, report, road_info)

    # Keep the underlying mudflats outside the same deck footprints.
    for cx, cy, hx, hy in WATERFRONT_CLEAR_BOXES:
        aux["mang_m"][(np.abs(GX - cx) <= hx) & (np.abs(GY - cy) <= hy)] = 0.0

    print("[7/7] splats + grass mask + road mask")
    write_splats(hq, slope, sdf_hi, aux, road_info)
    write_grass_mask(hq, slope, sdf_hi, aux, road_info)
    write_road_mask(road_info)
    bad = [s["name"] for s in report["sites"] if not s["flat_ok"]]
    print("non-flat pads:", bad or "none")
    for t in report["tunnels"]:
        print(" ", t["name"], "min surface", t["min_surface_z_over_interior"], "ok" if
              t["overburden_ok"] else "LOW")
    print("checks:", report["checks"])


if __name__ == "__main__":
    main()
