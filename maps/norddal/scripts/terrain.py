"""Norddal in id Tech 3 units. Every tile and mask is a slice of one south-up grid."""

from pathlib import Path

import numpy as np
from PIL import Image
from scipy.ndimage import gaussian_filter, map_coordinates

ROOT = Path(__file__).resolve().parents[1]
TERRAIN = ROOT / "terrain"
MASKS = ROOT / "src/maps/norddal"
CELL = 64
EXTENT = 16384
MIN_Z, MAX_Z = -512, 4608
AXIS = np.arange(-EXTENT, EXTENT + 1, CELL)
X, Y = np.meshgrid(AXIS, AXIS)

# x, y, finished floor, inward Y sign. Each portal removes one row of six cells.
SOUTH = (3584, -2560, 512, 1)
NORTH = (3072, -640, 640, -1)
MOUTH = 192
BEND = -1600
# The ice overlaps the snowbanks. Its visible edge follows the snow surface.
ICE_WIDTH = 1344
ICE_PROFILE = [(-6656, 0), (3584, 0), (4608, 64), (6592, 64)]
RAIL = 1792
WEST, EAST = -2880, 2880

# Centre, half extents and snow height. Hard edges belong to the rail abutments.
PADS = {
    "Barracks": (-6144, 1024, 512, 384, 1664),
    "West fort": (-4096, 640, 384, 384, RAIL),
    "Telegraph hut": (1792, 4608, 384, 320, 512),
    "Watch hut": (4096, -768, 256, 192, 1664),
    "Tent camp": (4352, -4096, 640, 448, 576),
    "Snow shed": (4608, 2816, 384, 256, 1536),
    "Avalanche lookout": (4864, 5760, 256, 256, 2304),
    "Water tower": (5888, 384, 384, 320, RAIL),
    "Siding": (6464, 320, 256, 256, RAIL),
    "Ticket hall": (8192, -448, 1216, 448, RAIL),
    "Woodshed": (11264, -1024, 512, 384, 1856),
}

# Graded trail centre lines. Level lead-ins at the edges of building pads keep
# their transitions independent of pad size. Forks share a control point.
TRAILS = [
    # West fort, snow road and covered descent from the barracks.
    [(-6144, 1024, 1664), (-5632, 1024, 1664), (-4480, 640, 1792), (-4096, 0, 1792)],
    [(-6144, 1408, 1664), (-5376, 2688, 1420), (-3968, 3456, 1088)],
    [(-4096, 1024, 1792), (-3200, 2176, 1430), (-3968, 3456, 1088),
     (-2688, 4416, 576), (-1280, 4608, 64), (-512, 4608, 64),
     (448, 4608, 160), (1408, 4608, 512)],
    # Quarry switchback to the ice.
    [(WEST, 0, RAIL), (-3392, -384, RAIL), (-4224, -1600, 1360),
     (-3008, -2688, 840), (-1536, -2112, 300), (-704, -2688, 0)],
    # Snow shed bypass, direct road below the lookout, and high traverse.
    [(1792, 4288, 512), (2240, 2944, 960), (3328, 2304, 1280),
     (4224, 2816, 1536), (4608, 2816, 1536), (4992, 2816, 1536),
     (5696, 1792, 1712), (5888, 704, RAIL)],
    [(2176, 4608, 512), (3712, 4160, 1000), (5184, 3776, 1392),
     (5696, 1792, 1712)],
    [(4992, 2816, 1536), (5184, 3776, 1392), (5824, 4544, 1856), (4864, 5504, 2304)],
    [(5120, 5760, 2304), (7040, 4992, 2176), (8384, 3136, 1970),
     (8256, 384, RAIL)],
    [(3328, 2304, 1280), (2880, 1344, 1536), (3072, 384, RAIL)],
    [(2240, 2944, 960), (1600, 1792, 544), (768, 896, 0)],
    # Station and woodshed each get a southern approach to the camp.
    [(9216, -448, RAIL), (10752, -1024, 1856)],
    [(11264, -1408, 1856), (10368, -3776, 1504), (8256, -5056, 1120),
     (6208, -4864, 768), (4992, -4096, 576)],
    [(8192, -1024, 1574), (7360, -2432, 1344), (6208, -3456, 976),
     (4992, -4096, 576)],
    # Both ends of the gallery have a route back down to the frozen channel.
    [(3712, -4096, 576), (3584, -3072, 512), SOUTH[:3]],
    [(3584, -3072, 512), (2560, -3456, 320), (768, -3776, 0)],
    [NORTH[:3], (2624, -576, 640), (2112, -896, 384), (768, -1280, 0)],
    [NORTH[:3], (3520, -576, 640), (3584, -1088, 792), (4032, -1216, 944),
     (4864, -1856, 1152),
     (6016, -1216, 1472), (5120, -640, 1600), (4352, -768, 1664)],
    [(4096, -576, 1664), (4096, -256, RAIL)],
]


def smooth(a, b, value):
    t = np.clip((value - a) / (b - a), 0, 1)
    return t * t * (3 - 2 * t)


def relief(rng, spacing):
    n = int(np.ceil(2 * EXTENT / spacing)) + 1
    field = rng.standard_normal((n, n))
    return map_coordinates(field, [(Y + EXTENT) / spacing, (X + EXTENT) / spacing])


def trail_surface():
    """Blend grades across switchback mitres, with a flat cross-section on straights."""
    distance = np.full(X.shape, np.inf)
    weight = np.zeros(X.shape)
    total = np.zeros(X.shape)
    for trail in TRAILS:
        for (x, y, z), (u, v, h) in zip(trail, trail[1:]):
            dx, dy = u - x, v - y
            t = np.clip(((X - x) * dx + (Y - y) * dy) / (dx**2 + dy**2), 0, 1)
            d = np.hypot(X - x - t * dx, Y - y - t * dy)
            distance = np.minimum(distance, d)
            w = np.exp(-(d / 112)**2)
            total += w * (z + t * (h - z))
            weight += w
    return distance, total / np.maximum(weight, 1e-18)


def rectangle(cx, cy, half_x, half_y):
    return np.hypot(np.maximum(abs(X - cx) - half_x, 0), np.maximum(abs(Y - cy) - half_y, 0))


def landscape():
    rng = np.random.default_rng(19400414)
    broad, spine, crags, snow = [relief(rng, s) for s in (4096, 1792, 576, 160)]
    rim = smooth(0, 5500, np.maximum.reduce((-X - 6200, X - 11000, abs(Y) - 5200)))
    bank = abs(X - 160 * np.sin(Y / 890) - 85 * crags)
    valley = smooth(640, 3840 + 240 * spine, bank)
    rock = 1780 + 310 * broad + 205 * spine + 84 * crags + 18 * snow
    hills = 3600 + 400 * broad + 420 * (0.6 - abs(spine)) + 130 * crags + 35 * snow
    height = (1 - rim) * valley * rock + rim * hills

    # First shape broad cuts. Later diffuse the shoulders without moving the road.
    distance, grade = trail_surface()
    height += (grade - height) * (1 - smooth(128, 800, distance))
    fixed = distance <= 144
    height = np.where(fixed, grade, height)
    pad = np.full(X.shape, np.inf)

    def lock(mask, z):
        fixed[mask] = True
        height[mask] = z

    for cx, cy, hx, hy, z in PADS.values():
        d = rectangle(cx, cy, hx, hy)
        pad = np.minimum(pad, d)
        lock(d == 0, z)

    rail = ((X >= -6912) & (X <= WEST)) | ((X >= EAST) & (X <= 10240))
    lock(rail & (abs(Y) <= 256), RAIL)
    lock((abs(X) >= 2880) & (abs(X) <= 3456) & (abs(Y) <= 448), RAIL)
    # Keep the stair flights out in free air, beside the south girder.
    lock((abs(X) == 2816) & (abs(Y) <= 448), 1376)
    lock((abs(X) == 2560) & (abs(Y) <= 448), 1088)
    for x in (-1728, 1728):
        lock(rectangle(x, 0, 192, 256) == 0, 448)

    ice = np.interp(Y, *zip(*ICE_PROFILE))
    upstream = smooth(3456, 4608, Y)
    centre = 156 * np.sin(Y / 690) - 460 * upstream
    width = 628 + 96 * np.cos(Y / 438) - 224 * upstream
    edge = abs(X - centre) - width + 44 * crags + 15 * snow
    edge = np.minimum(edge, abs(X) - 720 + np.maximum(0, abs(Y) - 320))
    river = (edge < 196) & (abs(Y) <= 6208)
    shore = ice - 8 + 24 * smooth(-48, 196, edge)
    lock(river, shore[river])
    # Bury both lateral edges so no vertical ice face is exposed at low points.
    margin = (abs(X) >= ICE_WIDTH-64) & (abs(X) <= ICE_WIDTH+64) & (abs(Y) <= 6592)
    lock(margin, np.maximum(height[margin], ice[margin]+6))

    # Cellar toe opens one cell south of the station platform.
    lock((abs(X - 8192) <= 448) & (Y >= -1088) & (Y <= -896), 1574)
    lock((abs(X - 8192) <= 448) & (Y == -832), RAIL)

    # Cover the entire dogleg, including the corners of the offset chamber.
    for x, y, z, inward in (SOUTH, NORTH):
        depth = (Y - y) * inward
        cover = (abs(X - x) <= 256) & (depth >= CELL) & ((BEND - Y) * inward >= -256)
        lock(cover, np.maximum(1088, height[cover]))
        lock((abs(X - x) <= MOUTH + CELL) & (depth == CELL), 1088)
        lock((abs(X - x) <= MOUTH + CELL) & (depth <= 0) & (depth >= -128), z - 2)
    lock(rectangle(3328, BEND, 512, 192) == 0, 1152)

    # Local diffusion preserves the high-frequency ridges beyond the earthworks.
    original = height.copy()
    for _ in range(48):
        relaxed = gaussian_filter(height, 0.84)
        height = np.where(fixed, original, 0.985 * relaxed + 0.015 * original)
    heights = np.rint(np.clip((height - MIN_Z) / (MAX_Z - MIN_Z), 0, 1) * 65535).astype("uint16")
    decoded = MIN_Z + heights.astype(float) * ((MAX_Z - MIN_Z) / 65535)
    dy, dx = np.gradient(decoded, CELL)
    slope = np.hypot(dx, dy)
    road = 1 - smooth(64, 168, distance + 9 * snow)
    road *= 1 - smooth(0.65, 1.2, slope)
    packed = np.maximum(road, (1 - smooth(0, 160, pad)) * 0.86)
    ballast = rail * (1 - smooth(56, 148, abs(Y) + 7 * snow))
    granite = smooth(0.4, 0.92, slope + 0.09 * crags + 0.044 * snow)
    granite = np.maximum(granite, smooth(3100, 4400, decoded) * smooth(0.1, 0.7, spine))
    weights = np.stack([(1 - granite) * (1 - packed), packed, granite * (1 - packed)], axis=-1)
    splat = np.concatenate((weights * (1 - ballast[..., None]), ballast[..., None]), axis=-1)
    # Quantize cumulative weights to keep the four bytes summing to 255.
    splat = np.diff(np.rint(splat.cumsum(axis=-1) * 255), prepend=0, axis=-1).astype("uint8")

    exclusion = np.minimum(distance - 192, pad - 128)
    exclusion = np.minimum(exclusion, np.where(rail, abs(Y) - 320, np.inf))
    exclusion = np.minimum(exclusion, rectangle(3328, BEND, 640, 1216))
    # Keep sightlines through the valley and prevent trees on either hidden gallery.
    exclusion = np.minimum(exclusion, rectangle(4200, 3780, 960, 850))
    exclusion = np.minimum(exclusion, rectangle(0, 0, 2870, 460))
    forest = (0.24 + 0.76*smooth(-1.12, 0.4, crags + 0.35*snow))
    forest *= 1 - smooth(7500, 11600, np.maximum(abs(Y), abs(X-2000)*0.65))
    Image.fromarray((forest*255).astype("uint8")).save(TERRAIN / "forest.png")
    Image.fromarray(((exclusion < 72)*255).astype("uint8")).save(TERRAIN / "exclusions.png")
    moisture = 1 - smooth(0, 768, decoded)
    growth = smooth(0, 192, exclusion) * (1 - smooth(0.25, 0.55, slope))
    growth *= smooth(24, 96, decoded) * (1 - smooth(1900, 2450, decoded))
    grass = np.stack((growth, 1 - smooth(120, 352, distance), moisture), axis=-1)
    return heights, splat, grass, dx, dy


def generate():
    TERRAIN.mkdir(exist_ok=True)
    MASKS.mkdir(parents=True, exist_ok=True)
    heights, splat, grass, dx, dy = landscape()
    for j in range(2):
        for i in range(2):
            section = np.s_[256*j:256*j+257, 256*i:256*i+257]
            Image.fromarray(heights[section]).save(TERRAIN / f"tile_{i}{j}_height.png")
            Image.fromarray(splat[section]).save(MASKS / f"splat_{2*j+i}.png")
    Image.fromarray(np.rint(grass * 255).astype("uint8")).save(MASKS / "grass_mask.png")

    # North-up authoring views only. Keep runtime rasters in increasing Y order.
    light = (0.5 * dx - 0.5 * dy + 0.707) / np.sqrt(1 + dx**2 + dy**2)
    color = np.array([45, 79, 104]) + heights[..., None] / 65535 * [158, 146, 131]
    shade = color * (0.6 + light[..., None] * 0.55)
    layers = splat.astype(float) @ np.array([[210, 228, 246], [242, 165, 55],
                                            [64, 75, 97], [148, 63, 82]]) / 255
    for name, data in (("heightmap", shade), ("layers", layers), ("growth", grass * 255)):
        Image.fromarray(np.clip(data[::-1], 0, 255).astype("uint8")).save(TERRAIN / f"preview_{name}.png")


if __name__ == "__main__":
    generate()
