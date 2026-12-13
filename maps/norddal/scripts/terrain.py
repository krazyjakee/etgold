"""Large-scale Norddal alpine terrain (65,536 x 65,536 u, 4x4 tiles, 64 u spacing).

Generates 16 seamless 257x257 16-bit heightfields, 16 RGBA splats, grass mask,
and layered forest/birch/shrub/exclusion masks around the S-curve mountain railway.
"""

from pathlib import Path

import numpy as np
from PIL import Image
from scipy.ndimage import gaussian_filter, map_coordinates

from track import (
    C2_X, C2_Y, C4_X, C4_Y, EAST, RAIL, TOTAL_TRAVEL, WEST, sample_centerline,
)

ROOT = Path(__file__).resolve().parents[1]
TERRAIN = ROOT / "terrain"
MASKS = ROOT / "src/maps/norddal"
CELL = 64
EXTENT = 32768  # 65,536 x 65,536 u across 4x4 tiles of 16,384 u
TILES = 4
MIN_Z, MAX_Z = -512, 5120
AXIS = np.arange(-EXTENT, EXTENT + 1, CELL)
X, Y = np.meshgrid(AXIS, AXIS)

# Natural ice tunnel on east side of frozen fjord river (south -> north dogleg).
SOUTH = (3584, -3584, 512, 1)
NORTH = (3072, -1472, 640, -1)
MOUTH = 4 * CELL
BEND = -2368


def rim_height(z, offset):
    """Shared snow crest across the rear edge of the eight open terrain cells."""
    return z + 504 - 176 * (offset / MOUTH) ** 2

# Frozen fjord channel runs N-S under Norddalsbrua.
ICE_WIDTH = 1600
ICE_PROFILE = [(-14336, 0), (5120, 0), (7168, 64), (12800, 64)]

# Key alpine landmark pads: (cx, cy, half_x, half_y, z).
# Ticket hall & woodshed sit at the East Station terminus; Alpine siding & water tower
# sit along the mountain cliff-ledge bend; Barracks & West fort guard the Narvik tunnel.
PADS = {
    "Barracks": (-9728, 1536, 512, 384, 1664),
    "West fort": (-5120, 1024, 384, 384, RAIL),
    "Telegraph hut": (2048, 6656, 384, 320, 512),
    "Watch hut": (4096, -896, 256, 192, 1664),
    "Tent camp": (8448, -10496, 640, 448, 640),
    "Snow shed": (6144, 3584, 384, 256, 1536),
    "Avalanche lookout": (6656, 7424, 256, 256, 2432),
    "Water tower": (10816, -4608, 384, 320, RAIL),
    "Siding": (10176, -3456, 256, 256, RAIL),
    "Ticket hall": (21632, -9920, 1216, 448, RAIL),
    "Woodshed": (24832, -10496, 512, 384, 1856),
}

# Graded trail network linking every spawn, outpost, bend, river approach and bridgehead.
TRAILS = [
    # West barracks -> West fort -> Bridge west end -> Narvik approach.
    [(-9728, 1536, 1664), (-8960, 1536, 1664), (-5760, 1024, RAIL), (-5120, 0, RAIL)],
    [(-9728, 1920, 1664), (-7680, 4096, 1280), (-4864, 5632, 920)],
    # West fort -> North snow road across frozen river narrows -> Telegraph hut.
    [(-5120, 1408, RAIL), (-4096, 3328, 1344), (-4864, 5632, 920),
     (-3072, 6656, 448), (-1408, 6656, 64), (-384, 6656, 64),
     (640, 6656, 192), (1664, 6656, 512)],
    # West quarry switchback down to frozen fjord ice.
    [(WEST, 0, RAIL), (-3584, -448, RAIL), (-4608, -2048, 1280),
     (-3200, -3584, 768), (-1792, -2816, 288), (-896, -3584, 0)],
    # Telegraph hut -> Snow shed bypass -> East bridgehead & North mountain bend.
    [(2048, 6336, 512), (2816, 4608, 960), (4352, 3328, 1344),
     (5760, 3584, 1536), (6144, 3584, 1536), (6528, 3584, 1536),
     (7168, 1792, 1728), (5888, 384, RAIL)],
    # Direct north road beneath Avalanche lookout (buried when Axis trigger slide).
    [(2432, 6656, 512), (4608, 5632, 1024), (6656, 4864, 1408),
     (7168, 1792, 1728)],
    # High traverse up to Avalanche lookout and down toward the mountain bend.
    [(6528, 3584, 1536), (6656, 4864, 1408), (7808, 5888, 1920), (6656, 7168, 2432)],
    [(6912, 7424, 2432), (9216, 6400, 2240), (10752, 3328, 2048),
     (10496, -896, RAIL), (10176, -3200, RAIL)],
    [(4352, 3328, 1344), (3584, 1792, 1536), (3456, 384, RAIL)],
    [(2816, 4608, 960), (1792, 2688, 480), (896, 1280, 0)],
    # Mountain bend siding & water tower links along Segment 3.
    [(10176, -3456, RAIL), (10816, -4608, RAIL)],
    [(10816, -4928, RAIL), (11264, -6400, 1664), (10240, -8704, 1120), (9088, -10496, 640)],
    # East Station -> Woodshed & southern valley routes to Tent camp.
    [(22848, -9920, RAIL), (24320, -10496, 1856)],
    [(24832, -10880, 1856), (22528, -13312, 1472), (17408, -13824, 1120),
     (12800, -12544, 832), (9088, -10496, 640)],
    [(21632, -10496, 1574), (18944, -12032, 1344), (14336, -11776, 960),
     (9088, -10496, 640)],
    # Tent camp -> Ice tunnel south mouth & frozen fjord river.
    [(7808, -10496, 640), (5632, -7936, 576), (3584, -4608, 512), SOUTH[:3]],
    [(5632, -7936, 576), (3072, -7680, 320), (896, -7168, 0)],
    [(3584, -4608, 512), (2304, -4608, 256), (896, -4864, 0)],
    # Ice tunnel north mouth -> river and switchback up to East Watch hut & bridgehead.
    [NORTH[:3], (3072, -1280, 640), (2432, -1152, 640), (1792, -1536, 352), (896, -1920, 0)],
    [(3072, -1280, 640), (3328, -1280, 640), (3648, -1472, 672),
     (3904, -1792, 832), (4352, -1792, 1024),
     (5248, -2304, 1280), (6016, -1408, 1504), (5120, -768, 1600), (4352, -896, 1664)],
    [(4096, -704, 1664), (4096, -256, RAIL)],
]


def smooth(a, b, value):
    t = np.clip((value - a) / (b - a), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def relief(rng, spacing):
    n = int(np.ceil(2 * EXTENT / spacing)) + 1
    field = rng.standard_normal((n, n))
    return map_coordinates(field, [(Y + EXTENT) / spacing, (X + EXTENT) / spacing])


def trail_surface():
    """Blend graded trails cleanly across switchbacks."""
    distance = np.full(X.shape, np.inf)
    weight = np.zeros(X.shape)
    total = np.zeros(X.shape)
    for trail in TRAILS:
        for (x, y, z), (u, v, h) in zip(trail, trail[1:]):
            dx, dy = u - x, v - y
            denom = dx * dx + dy * dy
            if denom < 1e-6:
                continue
            t = np.clip(((X - x) * dx + (Y - y) * dy) / denom, 0.0, 1.0)
            d = np.hypot(X - x - t * dx, Y - y - t * dy)
            distance = np.minimum(distance, d)
            w = np.exp(-((d / 128.0) ** 2))
            total += w * (z + t * (h - z))
            weight += w
    return distance, total / np.maximum(weight, 1e-18)


def railway_distance():
    """Distance from every grid point to the curved/straight railway centerline."""
    # Sample segments densely; exclude the open trestle span (WEST < X < EAST on Segment 5).
    pts = sample_centerline(s_min=-3584.0, s_max=TOTAL_TRAVEL + 4608.0, step=192.0)
    dist_all = np.full(X.shape, np.inf)
    dist_ground = np.full(X.shape, np.inf)
    for (s0, x0, y0, _), (s1, x1, y1, _) in zip(pts, pts[1:]):
        dx, dy = x1 - x0, y1 - y0
        denom = dx * dx + dy * dy
        if denom < 1e-6:
            continue
        t = np.clip(((X - x0) * dx + (Y - y0) * dy) / denom, 0.0, 1.0)
        d = np.hypot(X - x0 - t * dx, Y - y0 - t * dy)
        dist_all = np.minimum(dist_all, d)
        mx = 0.5 * (x0 + x1)
        my = 0.5 * (y0 + y1)
        # Skip the open bridge chasm (X in (WEST, EAST), Y near 0) to preserve the river gorge.
        if not (WEST < mx < EAST and abs(my) < 400.0):
            dist_ground = np.minimum(dist_ground, d)
    return dist_all, dist_ground


def rectangle(cx, cy, half_x, half_y):
    return np.hypot(np.maximum(np.abs(X - cx) - half_x, 0.0), np.maximum(np.abs(Y - cy) - half_y, 0.0))


def landscape():
    rng = np.random.default_rng(19400414)
    broad, spine, crags, snow = [relief(rng, s) for s in (6144, 2304, 768, 192)]

    # Outer alpine amphitheatre mountain ring framing the entire 65,536 u terrain.
    rim = smooth(
        0.0,
        9500.0,
        np.maximum.reduce((-X - 12500.0, X - 24800.0, Y - 11500.0, -Y - 13800.0)),
    )
    # Deep N-S fjord river gorge along X ~ 0.
    bank = np.abs(X - 240.0 * np.sin(Y / 1350.0) - 110.0 * crags)
    valley = smooth(768.0, 4480.0 + 320.0 * spine, bank)

    base_rock = 1760.0 + 320.0 * broad + 210.0 * spine + 90.0 * crags + 20.0 * snow
    outer_peaks = 3950.0 + 540.0 * broad + 480.0 * (0.65 - np.abs(spine)) + 160.0 * crags + 40.0 * snow
    height = (1.0 - rim) * valley * base_rock + rim * outer_peaks

    # Granite peaks inside the two bends.
    # 1. Katterat Peak (inside South Mountain Bend near C2 = (15360, -4864))
    r_katterat = np.hypot((X - (C2_X + 640.0)) * 0.95, (Y - (C2_Y + 512.0)) * 1.05)
    katterat = 2150.0 * (1.0 - smooth(700.0, 4200.0, r_katterat)) * (0.88 + 0.16 * crags)
    # 2. Mount Norddal Spur (inside North Mountain Bend near C4 = (4570, -4608))
    r_norddal = np.hypot((X - (C4_X + 1280.0)) * 1.05, (Y - (C4_Y - 1024.0)) * 0.92)
    norddal_peak = 1850.0 * (1.0 - smooth(600.0, 3800.0, r_norddal)) * (0.88 + 0.18 * crags)
    # 3. Northern ridge behind Avalanche lookout.
    r_avalanche = np.hypot((X - 7424.0) * 0.72, (Y - 9600.0) * 1.0)
    avalanche_ridge = 1450.0 * (1.0 - smooth(800.0, 4400.0, r_avalanche))
    height += katterat + norddal_peak + avalanche_ridge

    # Broad trail cuts before locking railway & building pads.
    distance, grade = trail_surface()
    height += (grade - height) * (1.0 - smooth(144.0, 896.0, distance))
    # Narrow the trail where it rounds the cornice below the high spawn shelf.
    throat = rectangle(3456, -1280, 192, 128)
    fixed = distance <= 80 + 80 * smooth(0, 320, throat)
    height = np.where(fixed, grade, height)

    # Lock building pads.
    pad = np.full(X.shape, np.inf)

    def lock(mask, z):
        fixed[mask] = True
        height[mask] = z

    for cx, cy, hx, hy, z in PADS.values():
        d = rectangle(cx, cy, hx, hy)
        pad = np.minimum(pad, d)
        lock(d == 0.0, z)

    # Flat, unobstructed forward spawns away from hut furnishings and yard carts.
    for x, y, hx, hy, z in ((20032, -9920, 384, 256, RAIL), (3648, -896, 192, 128, 1664)):
        d = rectangle(x, y, hx, hy)
        pad = np.minimum(pad, d)
        lock(d == 0.0, z)

    # Lock the rail shelf after blending the shoulders.
    rail_all, rail_ground = railway_distance()
    # Smooth mountain cut & embankment shoulders leading into the curved rail shelf.
    height += (RAIL - height) * (1.0 - smooth(288.0, 1216.0, rail_ground)) * (~fixed)
    lock(rail_ground <= 288.0, RAIL)
    # Round the shoulders into the two banks. Keep the last steep triangle
    # below the steel, including the entire width of the south stair landing.
    bank_x = np.abs(X)
    shoulder = np.hypot(np.maximum(0, bank_x - EAST - 256), np.maximum(0, np.abs(Y + 64) - 320))
    lock((bank_x >= EAST) & (shoulder <= CELL), RAIL)
    apron = (bank_x >= 1920) & (bank_x <= EAST) & (Y >= -448) & (Y <= 256)
    gorge = np.interp(bank_x, [1920, 2496, 2688, 2816, EAST], [448, 1060, 1504, RAIL - 8, RAIL - 1])
    lock(apron, gorge[apron])
    for x in (-1728.0, 1728.0):
        lock(rectangle(x, 0.0, 192.0, 256.0) == 0.0, 448.0)

    # Leave an apron around each portal, aligned to the rail shelf.
    lock(rectangle(-5440, 0, 384, 320) == 0, RAIL)

    # Frozen fjord river channel.
    ice = np.interp(Y, *zip(*ICE_PROFILE))
    upstream = smooth(4608.0, 6656.0, Y)
    centre = 220.0 * np.sin(Y / 1080.0) - 520.0 * upstream
    width = 768.0 + 128.0 * np.cos(Y / 680.0) - 240.0 * upstream
    edge = np.abs(X - centre) - width + 52.0 * crags + 18.0 * snow
    edge = np.minimum(edge, np.abs(X) - 780.0 + np.maximum(0.0, np.abs(Y) - 384.0))
    river = (edge < 224.0) & (Y >= -13824.0) & (Y <= 12288.0)
    shore = ice - 8.0 + 24.0 * smooth(-48.0, 224.0, edge)
    lock(river, shore[river])
    margin = (np.abs(X) >= ICE_WIDTH - 64.0) & (np.abs(X) <= ICE_WIDTH + 64.0) & (Y >= -14336.0) & (Y <= 12800.0)
    lock(margin, np.maximum(height[margin], ice[margin] + 6.0))

    # Station cellar toe opening south of Norddal Ticket hall.
    tx, ty = 21632.0, -9920.0
    lock((np.abs(X - tx) <= 448.0) & (Y >= ty - 640.0) & (Y <= ty - 448.0), 1574.0)
    lock((np.abs(X - tx) <= 448.0) & (Y == ty - 384.0), RAIL)

    # Drape a rounded ridge over the passage, allowing the surrounding
    # slopes to relax into the trails instead of locking rectangular mesas.
    ridge_x = NORTH[0] + (SOUTH[0] - NORTH[0]) * smooth(-384, 384, BEND - Y)
    width = 288 + 248 * (1 - smooth(128, 512, np.abs(Y - BEND)))
    flank = np.maximum(0, np.abs(X - ridge_x) - width)
    crown = 1312 + 72 * np.cos((Y - BEND) / 218) + 30 * np.sin((X - ridge_x) / 96)
    inside = np.minimum(Y - SOUTH[1], NORTH[1] - Y)
    cover = (inside >= 2 * CELL) & (flank == 0)
    weight = (1 - smooth(0, 512, flank)) * smooth(0, 256, inside)
    height += np.maximum(0, crown - height) * weight * (~fixed)
    height[cover] = np.maximum(height[cover], crown[cover])
    lock(cover, height[cover])
    # Keep the northern approach open between the bridgehead and the river fork.
    bowl = np.hypot((X - NORTH[0]) / 224, (Y + 1280) / 320)
    lock((Y >= NORTH[1]) & (bowl <= 1), NORTH[2] - 2)
    for x, y, z, inward in (SOUTH, NORTH):
        depth = (Y - y) * inward
        span = np.abs(X - x) <= MOUTH
        rim = span & (depth == CELL)
        lock(rim, rim_height(z, X[rim] - x))
        lock(span & (depth <= 0) & (depth >= -128), z - 2)

    # Relax non-locked shoulders smoothly while preserving sharp alpine ridges.
    original = height.copy()
    for _ in range(44):
        relaxed = gaussian_filter(height, 0.88)
        height = np.where(fixed, original, 0.985 * relaxed + 0.015 * original)

    # Feather the sawtooth edge of the diagonal road cut below the lookout.
    # Preserve the centre of each trail and the shed and lookout foundations.
    chute = 1 - smooth(0, 512, rectangle(5600, 5568, 1984, 1408))
    shoulder = smooth(72, 224, distance) * (1 - smooth(256, 512, distance))
    weight = chute * shoulder * smooth(0, 128, pad)
    height += weight * (gaussian_filter(height, 1.6) - height)

    heights = np.rint(np.clip((height - MIN_Z) / (MAX_Z - MIN_Z), 0.0, 1.0) * 65535.0).astype("uint16")
    decoded = MIN_Z + heights.astype(float) * ((MAX_Z - MIN_Z) / 65535.0)
    dy, dx = np.gradient(decoded, CELL)
    slope = np.hypot(dx, dy)

    # 4-channel splat: R=drift, G=packed snow, B=granite, A=ballast.
    road = 1.0 - smooth(72.0, 184.0, distance + 10.0 * snow)
    road *= 1.0 - smooth(0.65, 1.2, slope)
    packed = np.maximum(road, (1.0 - smooth(0.0, 176.0, pad)) * 0.86)
    ballast = 1.0 - smooth(64.0, 168.0, rail_ground + 8.0 * snow)
    granite = smooth(0.42, 0.94, slope + 0.10 * crags + 0.045 * snow)
    granite = np.maximum(granite, smooth(3000.0, 4300.0, decoded) * smooth(0.05, 0.72, spine))
    weights = np.stack([(1.0 - granite) * (1.0 - packed), packed, granite * (1.0 - packed)], axis=-1)
    splat = np.concatenate((weights * (1.0 - ballast[..., None]), ballast[..., None]), axis=-1)
    splat = np.diff(np.rint(splat.cumsum(axis=-1) * 255.0), prepend=0.0, axis=-1).astype("uint8")

    # Exclusions: keep trails, pads, entire curved railway, ice tunnel, avalanche chute & bridge clear.
    exclusion = np.minimum(distance - 208.0, pad - 144.0)
    exclusion = np.minimum(exclusion, rail_all - 340.0)
    exclusion = np.minimum(exclusion, rectangle(3328.0, BEND, 640.0, 1500.0))
    exclusion = np.minimum(exclusion, rectangle(5500.0, 5200.0, 1260.0, 1088.0))
    exclusion = np.minimum(exclusion, rectangle(0.0, 0.0, 2944.0, 480.0))
    # Keep station yard & siding clear.
    exclusion = np.minimum(exclusion, rectangle(21632.0, -9664.0, 1700.0, 820.0))

    exclusion = np.minimum(exclusion, rectangle(21632, -10496, 512, 256))

    # Separate the canopy, bank groves and undergrowth.
    playable_fade = 1.0 - smooth(13500.0, 25500.0, np.maximum(np.abs(Y + 1200.0) * 1.1, np.abs(X - 6000.0) * 0.78))
    # 1. Main conifer canopy (spruce + wide spruce + Scots pine + snag)
    forest = (0.28 + 0.72 * smooth(-1.05, 0.45, crags + 0.35 * snow)) * playable_fade
    # 2. Riverbank & clearing silver birch groves (lower elevations near frozen fjord & trails)
    near_water = 1.0 - smooth(64.0, 1250.0, decoded)
    birch = np.clip(near_water * (0.35 + 0.65 * smooth(-0.6, 0.6, spine - 0.3 * crags)), 0.0, 1.0) * playable_fade
    # 3. Dense understory bushes & shrubs (juniper, frosted willow, alpine heather)
    shrubs = (0.35 + 0.65 * smooth(-0.8, 0.55, -crags * 0.6 + 0.5 * snow)) * (1.0 - smooth(2200.0, 3100.0, decoded)) * playable_fade

    Image.fromarray(np.rint(np.clip(forest, 0, 1) * 255).astype("uint8")).save(TERRAIN / "forest.png")
    Image.fromarray(np.rint(np.clip(birch, 0, 1) * 255).astype("uint8")).save(TERRAIN / "birch.png")
    Image.fromarray(np.rint(np.clip(shrubs, 0, 1) * 255).astype("uint8")).save(TERRAIN / "shrubs.png")
    Image.fromarray(((exclusion < 72.0) * 255).astype("uint8")).save(TERRAIN / "exclusions.png")

    moisture = 1.0 - smooth(0.0, 960.0, decoded)
    growth = smooth(0.0, 192.0, exclusion) * (1.0 - smooth(0.25, 0.58, slope))
    growth *= smooth(24.0, 112.0, decoded) * (1.0 - smooth(2100.0, 2750.0, decoded))
    grass = np.stack((growth, 1.0 - smooth(128.0, 384.0, distance), moisture), axis=-1)
    return heights, splat, grass, dx, dy


def generate():
    TERRAIN.mkdir(exist_ok=True)
    MASKS.mkdir(parents=True, exist_ok=True)
    heights, splat, grass, dx, dy = landscape()
    for j in range(TILES):
        for i in range(TILES):
            section = np.s_[256 * j : 256 * j + 257, 256 * i : 256 * i + 257]
            Image.fromarray(heights[section]).save(TERRAIN / f"tile_{i}{j}_height.png")
            Image.fromarray(splat[section]).save(MASKS / f"splat_{TILES * j + i}.png")
    Image.fromarray(np.rint(grass * 255).astype("uint8")).save(MASKS / "grass_mask.png")

    light = (0.5 * dx - 0.5 * dy + 0.707) / np.sqrt(1.0 + dx * dx + dy * dy)
    color = np.array([45, 79, 104]) + heights[..., None] / 65535.0 * [158, 146, 131]
    shade = color * (0.6 + light[..., None] * 0.55)
    layers = splat.astype(float) @ np.array(
        [[210, 228, 246], [242, 165, 55], [64, 75, 97], [148, 63, 82]]
    ) / 255.0
    for name, data in (("heightmap", shade), ("layers", layers), ("growth", grass * 255)):
        Image.fromarray(np.clip(data[::-1], 0, 255).astype("uint8")).save(TERRAIN / f"preview_{name}.png")
    print(f"Generated {TILES}x{TILES} tiles ({2*EXTENT}x{2*EXTENT} u), track length {TOTAL_TRAVEL:.1f} u")


if __name__ == "__main__":
    generate()
