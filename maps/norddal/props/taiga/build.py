"""Generate Norddal's Nordic Taiga Vegetation Kit (8 varied tree & shrub species, LOD0 + LOD1).

All colors follow maps/norddal/PALETTE.md so spruce, Scots pine, winter birch,
dead snags, juniper bushes, frosted willow shrubs, and low alpine heather clumps
share one cohesive Nordic winter-night palette with natural height stratification.
"""

from math import cos, pi, sin, tau
from pathlib import Path
from random import Random
import sys

import bmesh
from mathutils import Vector

HERE = Path(__file__).resolve().parent
PACK = HERE.parents[1]
OUT_MODELS = PACK / "src/models/norddal"
TEX_DIR = HERE / "textures"
sys.path.insert(0, str(PACK.parents[1] / ".agents/skills/etgold-prop-pipeline/scripts"))
import blender_prop_lib as lib


def load_mats():
    names = [
        "spruce_bark",
        "pine_bark",
        "birch_bark",
        "snag_bark",
        "spruce_needles",
        "pine_needles",
        "juniper_needles",
        "willow_twigs",
        "heather_foliage",
        "snow",
    ]
    return {
        n: lib.make_original_material(n, TEX_DIR / f"{n}.png", roughness=0.88, metallic=0.0)
        for n in names
    }


def spray(mesh, origin, direction, length, width, drop, depth):
    """Diamond-section organic evergreen bough spray with drooping tip."""
    d = Vector((direction.x, direction.y, 0.0)).normalized()
    v = Vector((-d.y, d.x, 0.0))
    z = Vector((0.0, 0.0, 1.0))
    mid = origin + d * (length * 0.50) - z * (drop * 0.30)
    root = mesh.verts.new(origin)
    tip = mesh.verts.new(origin + d * length - z * drop)
    ring = [
        mesh.verts.new(mid + ofs)
        for ofs in (v * width, z * depth, -v * width, -z * depth)
    ]
    for a, b in zip(ring, ring[1:] + ring[:1]):
        mesh.faces.new((root, a, b))
        mesh.faces.new((tip, b, a))


def add_tapered_limb(bm, pts, radii, segs=6):
    """Build a closed curved wooden trunk or branch along 3D polyline `pts`."""
    rings = []
    for idx, (p, r) in enumerate(zip(pts, radii)):
        if idx == 0:
            t = (pts[1] - pts[0]).normalized()
        elif idx == len(pts) - 1:
            t = (pts[-1] - pts[-2]).normalized()
        else:
            t = (pts[idx + 1] - pts[idx - 1]).normalized()
        ref = Vector((1.0, 0.0, 0.0)) if abs(t.x) < 0.8 else Vector((0.0, 1.0, 0.0))
        u = t.cross(ref).normalized()
        v = t.cross(u).normalized()
        ring = []
        for k in range(segs):
            a = k * tau / segs
            ring.append(bm.verts.new(p + (u * cos(a) + v * sin(a)) * r))
        rings.append(ring)
    for r0, r1 in zip(rings, rings[1:]):
        for k in range(segs):
            nk = (k + 1) % segs
            bm.faces.new((r0[k], r0[nk], r1[nk], r1[k]))
    bm.faces.new(list(reversed(rings[0])))
    bm.faces.new(rings[-1])


def add_crown_puff(bm, center, rx, ry, rz, segs=7):
    """Low-poly faceted organic crown cushion (flatter bottom, rounded top)."""
    cx, cy, cz = center
    top = bm.verts.new((cx, cy, cz + rz))
    bot = bm.verts.new((cx, cy, cz - rz * 0.45))
    mid = []
    for k in range(segs):
        a = k * tau / segs
        wob = 0.88 + 0.22 * ((k * 3) % 5) / 4.0
        mid.append(bm.verts.new((cx + rx * wob * cos(a), cy + ry * wob * sin(a), cz)))
    for k in range(segs):
        nk = (k + 1) % segs
        bm.faces.new((mid[k], mid[nk], top))
        bm.faces.new((mid[nk], mid[k], bot))


def finalize_mesh(name, bm, mat, uv_scale=64.0, sway_z=None, sway_r=None):
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    obj = lib._link_mesh_object(name, bm, mat, recalc_normals=False)
    lib.apply_box_uv(obj, units_per_tile=uv_scale)
    if sway_z is not None:
        lib.apply_foliage_sway_weights(
            obj,
            z_min=sway_z[0],
            z_max=sway_z[1],
            radius_min=sway_r[0] if sway_r else 8.0,
            radius_max=sway_r[1] if sway_r else 120.0,
        )
    return obj


def export_prop(stem, far, preview=True):
    suffix = "_lod1" if far else ""
    if preview:
        lib.render_preview_sheet(
            HERE / f"preview_{stem}{suffix}.png",
            panel_size=288,
            samples=8,
            show_collision_panel=not far,
        )
    lib.export_glb(OUT_MODELS / f"{stem}{suffix}.glb", include_collision=not far)


def build_spruce(far=False, wide=False):
    lib.reset_scene()
    mats = load_mats()
    stem = "spruce_wide" if wide else "spruce"
    rng = Random(1941 if wide else 1940)

    height = 430.0 if wide else 510.0
    base_r = 12.5 if wide else 10.0
    trunk_bm = bmesh.new()
    segs = 6 if far else 9
    pts = [
        Vector((0.0, 0.0, -14.0)),
        Vector((rng.uniform(-3, 3), rng.uniform(-3, 3), height * 0.35)),
        Vector((rng.uniform(-5, 5), rng.uniform(-5, 5), height * 0.72)),
        Vector((0.0, 0.0, height)),
    ]
    add_tapered_limb(trunk_bm, pts, [base_r * 1.25, base_r * 0.75, base_r * 0.35, 1.0], segs=segs)
    finalize_mesh("trunk", trunk_bm, mats["spruce_bark"], uv_scale=72.0)

    if not far:
        lib.add_col_box("trunk", (0.0, 0.0, 125.0), (16.0 if wide else 13.0, 16.0 if wide else 13.0, 274.0), surface="wood")

    leaves, caps = bmesh.new(), bmesh.new()
    tiers = (10 if far else 13) if wide else (11 if far else 15)
    start_z = 78.0 if wide else 118.0
    span_z = height - start_z - 16.0
    max_len = 132.0 if wide else 94.0

    for i in range(tiers):
        f = i / max(tiers - 1, 1)
        length = max_len * ((1.0 - f * 0.88) ** (0.72 if wide else 0.78))
        count = (5 if far else 7) if wide else (5 if far else 6)
        for j in range(count):
            a = tau * (j / count + rng.uniform(-0.045, 0.045)) + i * 2.399
            d = Vector((cos(a), sin(a), 0.0))
            z = start_z + f * span_z + rng.uniform(-9.0, 9.0)
            base = Vector((0.0, 0.0, z))
            size = length * rng.uniform(0.76, 1.12)
            scale = 1.24 if far else 1.0
            drop = size * (0.56 if wide else 0.62)
            spray(leaves, base, d, size, size * 0.26 * scale, drop, size * 0.19 * scale)
            if rng.random() < (0.90 if wide else 0.82):
                spray(
                    caps,
                    base + Vector((0.0, 0.0, size * 0.08)),
                    d,
                    size * 0.94,
                    size * 0.23 * scale,
                    drop * 0.84,
                    size * 0.15 * scale,
                )
            if not far and size > 34.0:
                for sign in (-1.0, 1.0):
                    twig = Vector((cos(a + sign * 0.58), sin(a + sign * 0.58), 0.0))
                    foot = base + d * (size * 0.42) - Vector((0.0, 0.0, size * 0.12))
                    spray(leaves, foot, twig, size * 0.46, size * 0.12, drop * 0.52, size * 0.12)

    sway_z = (start_z, height) if not far else None
    sway_r = (10.0, max_len) if not far else None
    finalize_mesh("needles", leaves, mats["spruce_needles"], uv_scale=68.0, sway_z=sway_z, sway_r=sway_r)
    finalize_mesh("snow", caps, mats["snow"], uv_scale=72.0, sway_z=sway_z, sway_r=sway_r)
    export_prop(stem, far)


def build_pine_scots(far=False):
    """Nordic Scots pine: tall bare crooked lower trunk + layered organic pine bough crowns."""
    lib.reset_scene()
    mats = load_mats()
    rng = Random(1942)
    segs = 6 if far else 9

    trunk_bm = bmesh.new()
    trunk_pts = [
        Vector((0.0, 0.0, -14.0)),
        Vector((6.0, -4.0, 115.0)),
        Vector((14.0, 7.0, 240.0)),
        Vector((5.0, 13.0, 355.0)),
        Vector((-4.0, 5.0, 468.0)),
    ]
    add_tapered_limb(trunk_bm, trunk_pts, [14.0, 10.6, 8.0, 5.4, 2.2], segs=segs)

    # Spreading heavy upper limbs holding broad clusters of radiating pine sprays.
    limbs = [
        (trunk_pts[2], Vector((84.0, -56.0, 286.0)), 5.4, 2.0, 1.0),
        (trunk_pts[2] + Vector((0, 0, 34)), Vector((-82.0, -42.0, 326.0)), 5.0, 1.9, 1.0),
        (trunk_pts[3] - Vector((0, 0, 16)), Vector((72.0, 72.0, 386.0)), 4.6, 1.8, 0.95),
        (trunk_pts[3] + Vector((0, 0, 20)), Vector((-76.0, 62.0, 418.0)), 4.4, 1.7, 0.92),
        (trunk_pts[4] - Vector((0, 0, 44)), Vector((54.0, -30.0, 456.0)), 3.6, 1.4, 0.85),
        (trunk_pts[4] - Vector((0, 0, 14)), Vector((-48.0, -16.0, 476.0)), 3.2, 1.3, 0.82),
        (trunk_pts[4], Vector((12.0, 16.0, 494.0)), 2.8, 1.1, 0.78),
    ]
    crown_bm, snow_bm = bmesh.new(), bmesh.new()
    for idx, (start, end, r0, r1, sc) in enumerate(limbs):
        mid = start.lerp(end, 0.55) + Vector((0.0, 0.0, -10.0))
        add_tapered_limb(trunk_bm, [start, mid, end], [r0, (r0 + r1) * 0.5, r1], segs=5 if far else 7)
        # Fan dense organic pine bough sprays outward around each limb tip and mid-branch.
        anchors = [(end, 1.0), (mid.lerp(end, 0.55) + Vector((0, 0, 10)), 0.78)]
        for anchor, asc in anchors:
            n_fronds = (5 if far else 8) if asc > 0.8 else (3 if far else 5)
            for k in range(n_fronds):
                a = k * tau / n_fronds + idx * 1.13 + rng.uniform(-0.22, 0.22)
                d = Vector((cos(a), sin(a), 0.0))
                ln = rng.uniform(52.0, 78.0) * sc * asc
                drop = rng.uniform(6.0, 22.0) * sc
                w = ln * (0.34 if far else 0.29)
                dp = ln * (0.20 if far else 0.17)
                base = anchor + Vector((rng.uniform(-6, 6), rng.uniform(-6, 6), rng.uniform(-6, 10)))
                spray(crown_bm, base, d, ln, w, drop, dp)
                if rng.random() < 0.78:
                    spray(snow_bm, base + Vector((0, 0, dp * 0.52)), d, ln * 0.90, w * 0.86, drop * 0.78, dp * 0.65)

    finalize_mesh("trunk", trunk_bm, mats["pine_bark"], uv_scale=68.0)
    if not far:
        lib.add_col_box("trunk", (4.0, 2.0, 130.0), (18.0, 18.0, 280.0), surface="wood")

    sway_z = (250.0, 520.0) if not far else None
    sway_r = (16.0, 150.0) if not far else None
    finalize_mesh("crown", crown_bm, mats["pine_needles"], uv_scale=64.0, sway_z=sway_z, sway_r=sway_r)
    finalize_mesh("snow", snow_bm, mats["snow"], uv_scale=64.0, sway_z=sway_z, sway_r=sway_r)
    export_prop("pine_scots", far)


def build_birch_winter(far=False):
    """Nordic winter silver birch: pale peeling twin trunks & fine branching bare winter limbs."""
    lib.reset_scene()
    mats = load_mats()
    rng = Random(1943)
    segs = 5 if far else 8

    bark_bm = bmesh.new()
    twig_bm = bmesh.new()

    stems = [
        [
            Vector((0.0, 0.0, -12.0)),
            Vector((5.0, 6.0, 86.0)),
            Vector((16.0, 16.0, 192.0)),
            Vector((26.0, 24.0, 298.0)),
            Vector((32.0, 30.0, 392.0)),
        ],
        [
            Vector((-5.0, -3.0, -12.0)),
            Vector((-14.0, -11.0, 78.0)),
            Vector((-28.0, -20.0, 178.0)),
            Vector((-40.0, -26.0, 276.0)),
            Vector((-48.0, -22.0, 352.0)),
        ],
    ]
    for s_idx, pts in enumerate(stems):
        r0 = 9.2 if s_idx == 0 else 7.4
        add_tapered_limb(bark_bm, pts, [r0, r0 * 0.78, r0 * 0.56, r0 * 0.34, 1.3], segs=segs)
        # Ascending forked white-bark limbs splitting into fine russet winter birch twigs.
        for b_idx in range(1, len(pts)):
            origin = pts[b_idx]
            n_br = 2 if far else 4
            for k in range(n_br):
                ang = s_idx * 2.1 + b_idx * 1.85 + k * tau / n_br + rng.uniform(-0.28, 0.28)
                reach = rng.uniform(52.0, 88.0) * (1.18 - 0.17 * b_idx)
                rise = rng.uniform(44.0, 82.0) * (1.12 - 0.12 * b_idx)
                mid = origin + Vector((cos(ang) * reach * 0.52, sin(ang) * reach * 0.52, rise * 0.62))
                tip = origin + Vector((cos(ang) * reach, sin(ang) * reach, rise))
                add_tapered_limb(bark_bm, [origin, mid, tip], [3.4 - 0.45 * b_idx, 2.0, 0.8], segs=4 if far else 6)
                # Graceful forked fine winter twigs fanning out from mid and tip.
                n_twigs = 2 if far else 4
                for t_idx in range(n_twigs):
                    ta = ang + rng.uniform(-0.95, 0.95)
                    t_start = mid.lerp(tip, 0.35 + 0.65 * (t_idx / max(n_twigs - 1, 1)))
                    t_len = rng.uniform(28.0, 52.0)
                    t_mid = t_start + Vector((cos(ta) * t_len * 0.55, sin(ta) * t_len * 0.55, rng.uniform(8.0, 22.0)))
                    t_end = t_mid + Vector((cos(ta) * t_len * 0.50, sin(ta) * t_len * 0.50, rng.uniform(-16.0, 6.0)))
                    add_tapered_limb(twig_bm, [t_start, t_mid, t_end], [1.25, 0.85, 0.35], segs=4)

    finalize_mesh("bark", bark_bm, mats["birch_bark"], uv_scale=56.0)
    if not far:
        lib.add_col_box("trunk", (-2.0, 0.0, 120.0), (16.0, 16.0, 260.0), surface="wood")

    sway_z = (130.0, 430.0) if not far else None
    sway_r = (14.0, 130.0) if not far else None
    finalize_mesh("twigs", twig_bm, mats["willow_twigs"], uv_scale=40.0, sway_z=sway_z, sway_r=sway_r)
    export_prop("birch_winter", far)


def build_snag_spruce(far=False):
    """Weathered dead alpine spruce snag (stripped grey trunk + broken limbs)."""
    lib.reset_scene()
    mats = load_mats()
    rng = Random(1944)
    segs = 5 if far else 8

    wood_bm = bmesh.new()
    snow_bm = bmesh.new()
    pts = [
        Vector((0.0, 0.0, -14.0)),
        Vector((4.0, -3.0, 95.0)),
        Vector((11.0, -7.0, 210.0)),
        Vector((17.0, -10.0, 325.0)),
    ]
    add_tapered_limb(wood_bm, pts, [12.5, 9.2, 6.4, 3.0], segs=segs)

    for i in range(6 if far else 10):
        t = 0.25 + 0.68 * (i / 9.0)
        z = t * 320.0
        ox = 17.0 * t
        oy = -10.0 * t
        ang = i * 2.35 + rng.uniform(-0.2, 0.2)
        ln = rng.uniform(24.0, 56.0) * (1.15 - 0.55 * t)
        p0 = Vector((ox, oy, z))
        p1 = p0 + Vector((cos(ang) * ln, sin(ang) * ln, -ln * 0.28))
        add_tapered_limb(wood_bm, [p0, p1], [2.8, 0.9], segs=4 if far else 5)
        if not far and i % 3 == 0:
            d = Vector((cos(ang), sin(ang), 0.0))
            spray(snow_bm, p0 + Vector((0, 0, 3.0)), d, ln * 0.65, 5.5, ln * 0.16, 3.5)

    finalize_mesh("snag", wood_bm, mats["snag_bark"], uv_scale=64.0)
    if not far:
        finalize_mesh("snow", snow_bm, mats["snow"], uv_scale=48.0)
        lib.add_col_box("trunk", (6.0, -3.0, 125.0), (16.0, 16.0, 260.0), surface="wood")
    export_prop("snag_spruce", far)


def build_juniper_bush(far=False):
    """Ground-hugging spreading snow-laden Nordic juniper bush (~64 u tall, ~130 u wide)."""
    lib.reset_scene()
    mats = load_mats()
    rng = Random(1945)

    leaf_bm = bmesh.new()
    snow_bm = bmesh.new()

    # Three organic tiers of radiating evergreen bough fronds hugging the ground.
    tiers = (
        [(8.0, 62.0, 10.0, 7 if far else 11), (26.0, 52.0, 14.0, 6 if far else 9), (44.0, 36.0, 12.0, 4 if far else 6)]
    )
    for t_idx, (z0, max_l, drop_base, count) in enumerate(tiers):
        for k in range(count):
            a = k * tau / count + t_idx * 1.15 + rng.uniform(-0.18, 0.18)
            d = Vector((cos(a), sin(a), 0.0))
            ln = max_l * rng.uniform(0.78, 1.16)
            w = ln * (0.34 if far else 0.28)
            dp = ln * (0.24 if far else 0.21)
            base = Vector((rng.uniform(-6, 6), rng.uniform(-6, 6), z0 + rng.uniform(-3, 5)))
            spray(leaf_bm, base, d, ln, w, drop_base + rng.uniform(-4, 6), dp)
            if rng.random() < 0.82:
                spray(
                    snow_bm,
                    base + Vector((0, 0, dp * 0.50)),
                    d,
                    ln * 0.88,
                    w * 0.82,
                    (drop_base + 2.0) * 0.82,
                    dp * 0.58,
                )

    sway_z = (6.0, 68.0) if not far else None
    sway_r = (8.0, 82.0) if not far else None
    finalize_mesh("needles", leaf_bm, mats["juniper_needles"], uv_scale=44.0, sway_z=sway_z, sway_r=sway_r)
    finalize_mesh("snow", snow_bm, mats["snow"], uv_scale=44.0, sway_z=sway_z, sway_r=sway_r)
    export_prop("juniper_bush", far)


def build_willow_shrub(far=False):
    """Multi-stemmed frosted arctic willow / dwarf birch thicket (~82 u tall, bare branching stems)."""
    lib.reset_scene()
    mats = load_mats()
    rng = Random(1946)

    stem_bm = bmesh.new()
    twig_bm = bmesh.new()

    n_stems = 8 if far else 14
    for i in range(n_stems):
        ang = i * tau / n_stems + rng.uniform(-0.22, 0.22)
        reach = rng.uniform(34.0, 62.0)
        h = rng.uniform(44.0, 80.0)
        p0 = Vector((rng.uniform(-6, 6), rng.uniform(-6, 6), -6.0))
        p1 = Vector((cos(ang) * reach * 0.42, sin(ang) * reach * 0.42, h * 0.56))
        p2 = Vector((cos(ang) * reach, sin(ang) * reach, h))
        add_tapered_limb(stem_bm, [p0, p1, p2], [2.8, 1.8, 0.8], segs=4 if far else 5)
        # Branching slender winter shoots.
        n_sub = 1 if far else 3
        for j in range(n_sub):
            sa = ang + rng.uniform(-0.85, 0.85)
            s_origin = p1.lerp(p2, 0.25 + 0.55 * (j / max(n_sub, 1)))
            sl = rng.uniform(22.0, 38.0)
            s_tip = s_origin + Vector((cos(sa) * sl, sin(sa) * sl, rng.uniform(6.0, 22.0)))
            add_tapered_limb(twig_bm, [s_origin, s_tip], [1.2, 0.45], segs=4)

    sway_z = (8.0, 90.0) if not far else None
    sway_r = (6.0, 74.0) if not far else None
    finalize_mesh("stems", stem_bm, mats["spruce_bark"], uv_scale=40.0, sway_z=sway_z, sway_r=sway_r)
    finalize_mesh("twigs", twig_bm, mats["willow_twigs"], uv_scale=36.0, sway_z=sway_z, sway_r=sway_r)
    export_prop("willow_shrub", far)


def build_heather_clump(far=False):
    """Low ground-hugging alpine heather / bilberry winter shrub mat (~34 u tall, ~90 u wide)."""
    lib.reset_scene()
    mats = load_mats()
    rng = Random(1947)

    leaf_bm = bmesh.new()
    snow_bm = bmesh.new()

    # Low radiating sprays seated firmly into Z=-4 so there is never an undercut gap.
    for t_idx, (z0, max_l, drop_base, count) in enumerate([(4.0, 46.0, 4.0, 6 if far else 10), (16.0, 32.0, 6.0, 5 if far else 7)]):
        for k in range(count):
            a = k * tau / count + t_idx * 0.9 + rng.uniform(-0.22, 0.22)
            d = Vector((cos(a), sin(a), 0.0))
            ln = max_l * rng.uniform(0.75, 1.15)
            w = ln * (0.36 if far else 0.30)
            dp = ln * (0.28 if far else 0.24)
            base = Vector((rng.uniform(-5, 5), rng.uniform(-5, 5), z0 + rng.uniform(-2, 3)))
            spray(leaf_bm, base, d, ln, w, drop_base, dp)
            if rng.random() < 0.65:
                spray(snow_bm, base + Vector((0, 0, dp * 0.45)), d, ln * 0.82, w * 0.78, drop_base * 0.8, dp * 0.50)

    sway_z = (2.0, 36.0) if not far else None
    sway_r = (4.0, 52.0) if not far else None
    finalize_mesh("heather", leaf_bm, mats["heather_foliage"], uv_scale=36.0, sway_z=sway_z, sway_r=sway_r)
    finalize_mesh("snow", snow_bm, mats["snow"], uv_scale=36.0, sway_z=sway_z, sway_r=sway_r)
    export_prop("heather_clump", far)


def main():
    OUT_MODELS.mkdir(parents=True, exist_ok=True)
    for far in (False, True):
        build_spruce(far=far, wide=False)
        build_spruce(far=far, wide=True)
        build_pine_scots(far=far)
        build_birch_winter(far=far)
        build_snag_spruce(far=far)
        build_juniper_bush(far=far)
        build_willow_shrub(far=far)
        build_heather_clump(far=far)


if __name__ == "__main__":
    main()
