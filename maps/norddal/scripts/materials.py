"""Periodic winter materials and a direction-sampled ET farbox for Norddal."""

from math import sin, tau
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy.ndimage import gaussian_filter, map_coordinates
from scipy.spatial import cKDTree

OUT = Path(__file__).resolve().parents[1] / "src/textures/norddal"
SIZE = 512


def save(name, data, directory=OUT):
    Image.fromarray(np.clip(np.rint(data), 0, 255).astype("uint8")).save(directory / f"{name}.png")


def between(a, b, t):
    low = np.array(list(bytes.fromhex(a)))
    return low + t[..., None] * (np.array(list(bytes.fromhex(b))) - low)


def textures():
    rng = np.random.default_rng(1940)
    y, x = np.mgrid[:SIZE, :SIZE]

    def noise(scale):
        n = gaussian_filter(rng.standard_normal(x.shape), scale, mode="wrap")
        return (n - n.mean()) / n.std()

    def plates(count, warp):
        tree = cKDTree(rng.uniform(0, SIZE, (count, 2)), boxsize=SIZE)
        uv = np.stack([x + warp * noise(6), y + warp * noise(6)], axis=-1)
        d, idx = tree.query(uv % SIZE, k=2)
        return d[..., 1] - d[..., 0], rng.random(count)[idx[..., 0]]

    ground = []

    def layer(name, dark, pale, relief, strength, roughness):
        t = np.clip(relief, 0, 1)
        albedo = between(dark, pale, t)
        save(name, albedo)
        ground.append(albedo)
        height = gaussian_filter(t, 0.8, mode="wrap") * strength
        gx, gy = (np.roll(height, 1, axis) - np.roll(height, -1, axis) for axis in (1, 0))
        normal = np.stack([gx, gy, np.ones_like(t)], axis=-1)
        normal /= np.linalg.norm(normal, axis=-1, keepdims=True)
        save(name + "_n", (normal + 1) * 127.5)
        save(name + "_orm", np.stack([230 + 25*t, roughness + 18*t, 0*t], axis=-1))

    powder = noise((3, 19)) * 0.09 + noise(22) * 0.06
    layer("drift", "c0cedc", "e2e9ed", 0.56 + powder + 0.075 * noise(0.4), 0.35, 217)
    layer("packed", "91a1af", "b7c4cc", 0.48 + 0.1 * noise(8) + 0.11 * noise(1)
          - 0.14 * np.abs(noise((2, 8))) + 0.1, 0.7, 188)
    seams, slab = plates(48, 3)
    layer("granite", "414655", "727983", 0.31 + 0.35 * slab - 0.22 * np.exp(-seams / 3)
          + 0.12 * noise((2, 7)) + 0.11 * noise(0.5), 1.2, 193)
    seams, stone = plates(2900, 0.65)
    layer("ballast", "383941", "695f59", 0.18 + 0.55 * stone + 0.08 * noise(1)
          - 0.23 * np.exp(-seams / 1.4), 1.4, 207)

    seams, plate = plates(12, 1.6)
    ice = 0.3 + 0.17 * plate + 0.35 * np.exp(-seams / 1.7) + 0.07 * noise(14)
    save("ice", between("304560", "819cb5", ice))
    save("vault", between("244564", "91c5d9", ice + 0.08 * noise((26, 5))))
    boards = 0.46 + 0.1 * noise((0.7, 24)) + 0.1 * noise((5, 44)) - 0.4 * (y % 32 < 2)
    save("timber", between("51382c", "906d4b", boards))
    save("soot", between("191d24", "383940", 0.54 + 0.12 * noise(5)))
    save("red", between("852926", "f25830", 0.65 + 0.08 * noise(8)))
    save("steel", between("222934", "49515a", 0.56 + 0.07 * noise(9) + 0.06 * noise(1)))
    save("canvas", between("494a37", "837554", 0.6 + 0.09 * noise((28, 3))))
    save("lamp", between("d48b40", "ffd591", 0.7 + 0.12 * noise(32)))
    # Curled tapering sedge blades, alpha gutter on all sides for mipmaps.
    v, u = np.mgrid[0:128, 0:128]
    alpha = np.zeros(u.shape)
    for _ in range(26):
        h = rng.uniform(42, 120)
        t = (124 - v) / h
        stem = 64 + rng.uniform(-22, 22) + rng.uniform(-22, 22)*t + rng.uniform(-16,16)*t*t
        edge = 1.1 + rng.uniform(0.6, 1.6)*(1-t) - abs(u - stem)
        alpha = np.maximum(alpha, np.clip(edge,0,1) * (t>=0) * (t<=1) * (u>=3) * (u<=124))
    save("sedge", np.stack([255-0.4*v, 253-0.4*v, 242-0.4*v, alpha*255],axis=-1))
    spruce = OUT.parents[2] / "props/spruce/textures"
    spruce.mkdir(parents=True, exist_ok=True)
    save("bark", between("423931", "685947", 0.55 + 0.15 * noise((10, 2)) + 0.09 * noise(1))[:128,:128], spruce)
    save("needles", between("172b33", "3b5353", 0.64 + 0.18 * noise((3, 0.5)))[:128,:128], spruce)
    save("snow", ground[0][:128,:128], spruce)
    # Hot metal and weathered coach boards. Vertical rain tracks cut through
    # the oxidised paint, with a narrow line of exposed timber on each joint.
    corrosion = noise(4)*0.06 + noise((16,1))*0.08 + noise(0.32)*0.04
    save("iron", between("2c3138","737883",0.36 + corrosion + 0.08*noise(26)))
    save("brass", between("745032","daba7b",0.6 + corrosion))
    save("coach", between("142c26","567461",
                          0.58+corrosion-0.45*(x%32<2)+0.25*(x%32==2)))
    save("saddle", between("422621","955132",0.5+corrosion))
    save("freight", between("795739","c59a63",boards+corrosion))
    # Platform planks, dark seams, bolt pairs, compacted snow and tracked slush.
    plank = between("392f2e", "907258", boards.T + 0.08*noise((34,1)))
    plank[((x%32-14)**2+(y%256-10)**2)<6] *= 0.37
    traffic = 0.5+0.24*noise((10,25))+0.18*noise(4)+0.08*noise(0.6)
    for lane in (74,228,330,465):
        for j in range(10):
            t = j*51 + rng.integers(-5,6)
            across = y-lane-(-1)**j*8-10*sin(t*tau/512+lane)
            along = (x-t+256)%512-256
            across = (across+256)%512-256
            mask = ((along/12)**2+(across/6)**2<1) | (((along-18)/5)**2+(across/5)**2<1)
            traffic[mask] -= 0.48
    snow = np.clip((traffic-0.25)*1.6,0,1)[...,None]
    save("platform",plank*(1-snow)+ground[1]*snow)
    # A thin neutral reflection and isolated frost flecks. Warm colour comes
    # from the room visible behind this alpha-blended, non-emissive surface.
    streaks = noise((19, 2))
    frost = np.clip(noise(9)*0.14 + noise(0.5)*0.13 + streaks*0.05, 0, 1)
    pane = between("7895a8", "dfebf1", frost)
    save("pane", np.dstack((pane, 22 + frost*68)))
    # Each painted sign is projected exactly once onto its outward face.
    for name, label in [("station","NORDDAL"),("tickets","BILLETTER"),("freight_office","GODS"),
                        ("post","POST"),("telegraph","TELEGRAF"),("route","NARVIK"),
                        ("railway","N S B"),("coach_class","3. KLASSE"),("dispatch","KONTOR")]:
        board = Image.new("RGB",(512,128),"#1b302f")
        pen = ImageDraw.Draw(board)
        ink = "#fff1ce"
        pen.rectangle((7,7,504,120), outline=ink, width=4)
        font = ImageFont.truetype("DejaVuSans-Bold.ttf",min(93,int(610/len(label))))
        pen.text((256,61),label,font=font,fill=ink,anchor="mm")
        for u in (18,494):
            pen.ellipse((u-4,60,u+4,68),fill="#9f865d")
        save(name,np.asarray(board).astype(float)+(noise(0.6)[:128]*6)[...,None])
    preview = np.vstack([np.hstack(ground[:2]), np.hstack(ground[2:])])
    save("preview_materials", preview, OUT.parents[2] / "terrain")


def glacial_ice():
    """Pressure bands and trapped air in the vault, longitudinal frost on the shards."""
    rng = np.random.default_rng(1937)
    y, x = np.mgrid[:SIZE, :SIZE] * (tau / SIZE)

    def grain(scale):
        field = gaussian_filter(rng.standard_normal(x.shape), scale, mode="wrap")
        return field / field.std()

    phase = 3*y - x + 1.15*np.sin(x + y) + 0.42*np.sin(2*x - y) + 0.09*grain(14)
    veins = np.exp(-np.abs(np.sin(phase + 0.018*grain(3))) * 24)
    bubbles = np.maximum(0, grain(0.8) - 2.3)
    bands = 0.46 + 0.15*np.cos(phase) + 0.085*grain((9, 34)) + 0.045*grain(2)
    save("glacier", between("173756", "8fdae7", bands + 0.31*veins + 0.23*bubbles))
    rime = 0.54 + 0.13*grain((36, 5)) + 0.08*grain((14, 1)) + 0.07*grain(2)
    save("rime", between("4a91af", "e1fbff", rime + 0.24*veins + 0.18*bubbles))


def textiles():
    """Short diagonal wool twill, faded at the ridges of the weave."""
    rack = OUT.parents[2] / "props/winter_rack/textures"
    rack.mkdir(parents=True, exist_ok=True)
    rng = np.random.default_rng(1911)
    y, x = np.mgrid[:128, :128]
    nap = rng.normal(size=x.shape)
    twill = 0.52 + 0.14*nap + 0.09*np.sin((x+y)*tau/4)
    twill += 0.39*gaussian_filter(nap, (3, 1), mode="wrap")
    for name, dark, light in (
        ("navy", "172136", "506886"), ("moss", "3c3a25", "929263"),
        ("rust", "6c2218", "da5333"), ("linen", "978468", "fff6de"),
    ):
        fabric = between(dark, light, twill)
        save(name, fabric, rack)
        if name != "moss":
            save(name, fabric)
    # Eight-pointed stars and a double row of diamonds on the rag rugs.
    a, b = abs(x%32-16), abs(y%32-16)
    star = (np.maximum(a,b) <= 11) & ((np.minimum(a,b) <= 3) | (abs(a-b) <= 2))
    ribbon = (abs(a+b-13) <= 2) | (b <= 2)
    band = (y//32)%2 == 1
    pattern = np.where(band, ribbon, star)
    field = np.where(band[...,None], between("192136","415778",twill),
                     between("6e2219","ba5133",twill))
    save("runner", np.where(pattern[...,None], between("997955","eed6ac",twill), field))
    # Solid oak posts and varnished ash skis have no plank seams.
    grain = gaussian_filter(nap, (9, 0.6), mode="wrap")
    grain = 0.52 + 0.065*nap + 1.35*grain
    save("oak", between("493424", "c58e5a", grain), rack)
    save("ash", between("985220", "ffcc67", grain), rack)
    for name in ("saddle", "brass"):
        Image.open(OUT / f"{name}.png").resize((128,128)).save(rack / f"{name}.png")


def paper():
    """A fictional local paper for the tables and carriage seats."""
    sheet = Image.new("RGB", (256,256), "#dfd2af")
    pen = ImageDraw.Draw(sheet)
    font = ImageFont.truetype("DejaVuSerif-Bold.ttf", 23)
    pen.text((128,22), "Norddal Tidende", fill="#332e29", anchor="mm", font=font)
    for y in (40, 46, 237):
        pen.line((8,y,248,y),fill="#38322b",width=2)
    rng = np.random.default_rng(17)
    for col in range(4):
        x = 10+60*col
        top = 60
        if col in (1,2):
            top = 132
        pen.rectangle((x,top-4,x+54,top), fill="#4e463c")
        for y in range(top+4,230,5):
            pen.line((x,y,x+rng.integers(39,55),y),fill="#716655",width=2)
    # Woodcut of the trestle across the valley.
    pen.rectangle((70,56,184,117), fill="#908471")
    pen.polygon([(70,60),(125,112),(184,60),(184,117),(70,117)], fill="#d1c6a5")
    pen.line((70,75,184,75), fill="#38322b", width=4)
    for x in range(77,184,19):
        pen.line((x,76,x,117), fill="#38322b", width=3)
    pen.line((126,0,126,255), fill="#ac997d",width=2)
    save("newspaper", np.asarray(sheet))


def night():
    # Inverse of sky_farbox_uv, including ET's unusual order of side faces.
    v, u = (np.mgrid[:SIZE, :SIZE] + 0.5) / SIZE
    s, t = 2*u - 1, 1 - 2*v
    a = np.ones_like(s)
    faces = {"rt": (a, -s, t), "lf": (-a, s, t), "bk": (s, a, t),
             "ft": (-s, -a, t), "up": (-t, -s, a), "dn": (t, -s, -a)}
    rng = np.random.default_rng(84)
    wisps = rng.standard_normal((64, 64, 64))
    for face, rays in faces.items():
        x, y, z = rays / np.sqrt(1 + s*s + t*t)
        sky = between("040a18", "182842", np.exp(-4 * z.clip(0)))
        haze = map_coordinates(wisps, [8*x, 8*y, 24*z], mode="grid-wrap", order=1)
        glow = np.maximum(0, 0.5 * (y - x) + np.sqrt(0.5) * z)
        sky += (glow**16 * 12 + glow**240 * 48 + (glow > 0.9996) * 140)[..., None]
        stars = (rng.random(s.shape) > 0.9993) * rng.uniform(30, 145, s.shape)
        sky += (haze * 5 + stars * (z > 0.15) * (haze < 0.3))[..., None]
        save("night_" + face, sky)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    textures()
    glacial_ice()
    textiles()
    paper()
    night()
