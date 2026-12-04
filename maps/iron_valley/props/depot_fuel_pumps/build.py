#!/usr/bin/env python3
"""Deterministic Blender builder for `depot_fuel_pumps` (+ `depot_fuel_pumps_destroyed`).

The Rail Depot vehicle fuel point (egw_objective destructible, effect vehicle_depot): a raised
concrete plinth carrying a horizontal riveted fuel storage tank on two concrete saddles (+Y half)
and two 1940s fuel pumps with glass globes and hoses (-Y half, the vehicle side), joined by
fuel pipes, with a ladder and filler hatch on the tank.

The destroyed variant (`depot_fuel_pumps_destroyed`, same origin) keeps the cracked plinth; the
ruptured, scorched tank has rolled off its west saddle, one pump lies toppled and the other is
bent over, with concrete rubble and twisted pipe around.

Origin: ground level at the plinth centre; pumps face -Y. Plinth x -128..128, y -88..88,
top at Z = 12; tank top Z = 120.

Usage:
    blender --background --python maps/iron_valley/props/depot_fuel_pumps/build.py -- \
      [--variant intact|destroyed|both] [--preview-manifest /tmp/.../textures.json]
"""

from __future__ import annotations

import argparse
import math
import sys
from pathlib import Path

from mathutils import Matrix, Vector

PROP_DIR = Path(__file__).resolve().parent
REPO_ROOT = PROP_DIR
for candidate in [PROP_DIR, *PROP_DIR.parents, Path.cwd()]:
    if (candidate / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts").is_dir():
        REPO_ROOT = candidate
        break
sys.path.insert(0, str(REPO_ROOT / ".agents" / "skills" / "etgold-prop-pipeline" / "scripts"))
import blender_prop_lib as prop_lib  # noqa: E402
import blender_mesh_kit as kit  # noqa: E402

PL_HX, PL_HY, PL_TOP, PL_SINK = 128.0, 88.0, 12.0, -10.0
TANK_R = 40.0
TANK_HALF = 88.0
TANK_Y = 30.0
TANK_Z = PL_TOP + 22.0 + TANK_R  # axis height
PUMP_XS = (-52.0, 52.0)
PUMP_Y = -56.0


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--preview-manifest")
    p.add_argument("--skip-preview", action="store_true")
    p.add_argument("--variant", choices=("intact", "destroyed", "both"), default="both")
    return p.parse_args(argv)


def make_accs(manifest: dict, sfx: str, *, destroyed: bool) -> dict:
    v = prop_lib.make_vfs_material
    tank_tex = "textures/metal_misc/ametal_m03" if destroyed else "textures/factory_sd/metal_wall1"
    return {
        "concrete": kit.Acc("fp_concrete" + sfx, v("textures/miltary_wall/concrete_c05", fallback_srgb=(0.36, 0.36, 0.34), roughness=0.92, preview_manifest=manifest), units_per_tile=128.0),
        # the ruptured tank shows its inside through the torn end: double-sided
        "tank": kit.Acc("fp_tank" + sfx, v(tank_tex, fallback_srgb=(0.16, 0.17, 0.18), roughness=0.6, metallic=0.5, double_sided=destroyed, preview_manifest=manifest), units_per_tile=96.0),
        "pump": kit.Acc("fp_pumps" + sfx, v("textures/metal_misc/metal_m06", fallback_srgb=(0.22, 0.20, 0.19), roughness=0.55, metallic=0.5, preview_manifest=manifest), units_per_tile=48.0),
        "pipe": kit.Acc("fp_pipes" + sfx, v("textures/metals_sd/detail_b", fallback_srgb=(0.1316, 0.1345, 0.1054), roughness=0.5, metallic=0.75, preview_manifest=manifest), units_per_tile=32.0),
        "dial": kit.Acc("fp_dials" + sfx, v("textures/props/controlpanel_c02", fallback_srgb=(0.25, 0.24, 0.22), roughness=0.5, preview_manifest=manifest), box_uv=False),
        "hose": kit.Acc("fp_hose" + sfx, v("textures/props/cable_m01", fallback_srgb=(0.12, 0.11, 0.1), roughness=0.85, preview_manifest=manifest), units_per_tile=32.0),
    }


def add_plinth(c: kit.Acc, *, lod1: bool, cracked: bool) -> None:
    ch = 3.0
    pts = []
    for sx in (-1.0, 1.0):
        for sy in (-1.0, 1.0):
            pts += [(sx * PL_HX, sy * PL_HY, PL_SINK), (sx * PL_HX, sy * PL_HY, PL_TOP - ch), (sx * (PL_HX - ch), sy * (PL_HY - ch), PL_TOP)]
    if cracked and not lod1:
        # split the slab into two hulls with a sunken, tilted west half
        west = [(min(x, -18.0 if z > 0 else -10.0), y, z - (4.0 if x < 0 and z > 0 else 0.0)) for x, y, z in pts if x < 0] + [(-14.0, -PL_HY, PL_SINK), (-14.0, PL_HY, PL_SINK), (-20.0, -PL_HY, PL_TOP - 5.0), (-12.0, PL_HY, PL_TOP - 4.0)]
        east = [p for p in pts if p[0] > 0] + [(-6.0, -PL_HY, PL_SINK), (-6.0, PL_HY, PL_SINK), (-10.0, -PL_HY, PL_TOP), (-2.0, PL_HY, PL_TOP)]
        c.hull(west)
        c.hull(east)
    else:
        c.hull(pts)
    # tank saddles
    if not cracked:
        for x in (-TANK_HALF + 26.0, TANK_HALF - 26.0):
            c.box((x, TANK_Y, PL_TOP + 14.0), (18.0, TANK_R * 1.6, 28.0))
    else:
        c.box((TANK_HALF - 26.0, TANK_Y, PL_TOP + 14.0), (18.0, TANK_R * 1.6, 28.0))
        c.box((-TANK_HALF + 26.0, TANK_Y + 4.0, PL_TOP + 6.0), (18.0, TANK_R * 1.5, 16.0), rot=(8.0, 0.0, 10.0))
    # pump island kerb
    c.box((0.0, PUMP_Y, PL_TOP + 3.0), (2.0 * PUMP_XS[1] + 40.0, 30.0, 6.0))


def add_tank(acc: kit.Acc, pipe: kit.Acc, xform: Matrix, *, lod1: bool, seg: int, half: float = TANK_HALF, left_cap: bool = True, right_cap: bool = True) -> None:
    def P(x, y, z):
        return xform @ Vector((x, y, z))

    acc.cyl(P(-half, 0, 0), P(half, 0, 0), TANK_R, seg=seg, caps=False)
    cap_rot = xform.to_3x3()
    for sx, keep in ((-1.0, left_cap), (1.0, right_cap)):
        if not keep:
            continue
        m = Matrix.Translation(P(sx * half, 0, 0)) @ cap_rot.to_4x4() @ Matrix.Diagonal((0.32, 1.0, 1.0, 1.0))
        tmp_pts = []
        for i in range(seg):
            a = 2 * math.pi * i / seg
            for t in (0.0, 0.55, 0.85):
                r = TANK_R * math.cos(t * math.pi / 2)
                tmp_pts.append((sx * TANK_R * math.sin(t * math.pi / 2), r * math.cos(a), r * math.sin(a)))
        acc.hull(tmp_pts, matrix=m)
    if not lod1:
        # riveted girth bands
        for x in (-half * 0.5, 0.0, half * 0.5):
            if abs(x) < half - 4.0:
                pipe.cyl(P(x - 1.5, 0, 0), P(x + 1.5, 0, 0), TANK_R + 1.2, seg=seg, caps=False)


def add_tank_fittings(pipe: kit.Acc, xform: Matrix) -> None:
    def P(x, y, z):
        return xform @ Vector((x, y, z))

    # filler hatch + vent on top, ladder on the -Y flank
    pipe.cyl(P(-20, 0, TANK_R - 2), P(-20, 0, TANK_R + 7), 11.0, seg=10)
    pipe.cyl(P(30, 0, TANK_R - 2), P(30, 0, TANK_R + 18), 2.5, seg=6)
    pipe.cyl(P(30, 0, TANK_R + 18), P(30, 0, TANK_R + 20), 5.0, seg=6)
    for x in (-46.0, -30.0):
        pipe.prism(P(x, -TANK_R + 2, -TANK_R - 18), P(x, -TANK_R - 8, TANK_R - 6), 2.0)
    for i in range(6):
        t = (i + 0.5) / 6.0
        a = P(-46, -TANK_R + 2, -TANK_R - 18).lerp(P(-46, -TANK_R - 8, TANK_R - 6), t)
        b = P(-30, -TANK_R + 2, -TANK_R - 18).lerp(P(-30, -TANK_R - 8, TANK_R - 6), t)
        pipe.prism(a, b, 1.6)


def add_pump(pump: kit.Acc, dial: kit.Acc, pipe: kit.Acc, hose: kit.Acc, xform: Matrix, *, lod1: bool) -> None:
    def P(x, y, z):
        return xform @ Vector((x, y, z))

    rot = xform.to_3x3().to_4x4()
    # cabinet, head, globe (local frame: pump stands at origin, faces -Y)
    pump.box((0, 0, 0), (22.0, 16.0, 64.0), matrix=Matrix.Translation(P(0, 0, 32.0)) @ rot)
    pump.box((0, 0, 0), (26.0, 18.0, 22.0), matrix=Matrix.Translation(P(0, 0, 75.0)) @ rot, bevel=0.0 if lod1 else 1.0)
    pump.box((0, 0, 0), (24.0, 18.0, 4.0), matrix=Matrix.Translation(P(0, 0, 3.0)) @ rot)
    pump.sphere(P(0, 0, 95.0), 8.0, seg=8 if lod1 else 10, rings=5 if lod1 else 6)
    # dial face on -Y
    f = [P(-11, -9.2, 66), P(11, -9.2, 66), P(11, -9.2, 84), P(-11, -9.2, 84)]
    dial.poly([tuple(p) for p in f], [(0.05, 0.25), (0.55, 0.25), (0.55, 0.75), (0.05, 0.75)])
    if not lod1:
        # nozzle holster + hose loop
        pump.box((0, 0, 0), (4.0, 6.0, 10.0), matrix=Matrix.Translation(P(12.5, -2, 52)) @ rot)
        pts = [P(10, -6, 60), P(16, -14, 40), P(14, -16, 18), P(8, -12, 10), P(13, -4, 48)]
        for a, b in zip(pts[:-1], pts[1:]):
            hose.prism(a, b, 2.4)


def build_intact(accs: dict, *, lod1: bool) -> None:
    seg = 12 if lod1 else 18
    add_plinth(accs["concrete"], lod1=lod1, cracked=False)
    tank_x = Matrix.Translation((0.0, TANK_Y, TANK_Z))
    add_tank(accs["tank"], accs["pipe"], tank_x, lod1=lod1, seg=seg)
    if not lod1:
        add_tank_fittings(accs["pipe"], tank_x)
    for x in PUMP_XS:
        add_pump(accs["pump"], accs["dial"], accs["pipe"], accs["hose"], Matrix.Translation((x, PUMP_Y, PL_TOP + 6.0)), lod1=lod1)
    # supply pipe: tank belly -> along the plinth -> each pump
    y_run = PUMP_Y + 14.0
    accs["pipe"].cyl((0.0, TANK_Y - TANK_R + 6.0, TANK_Z - TANK_R + 4.0), (0.0, y_run, PL_TOP + 3.0), 2.6, seg=6)
    accs["pipe"].cyl((PUMP_XS[0], y_run, PL_TOP + 3.0), (PUMP_XS[1], y_run, PL_TOP + 3.0), 2.6, seg=6)
    for x in PUMP_XS:
        accs["pipe"].cyl((x, y_run, PL_TOP + 3.0), (x, PUMP_Y + 6.0, PL_TOP + 8.0), 2.6, seg=6)
    if not lod1:
        # valve wheel at the tank outlet
        accs["pipe"].cyl((-3.0, y_run + 30.0, PL_TOP + 22.0), (3.0, y_run + 30.0, PL_TOP + 22.0), 7.0, seg=10)


def wreck_xform() -> Matrix:
    """Ruptured tank pose: west (open) end dropped onto the cracked plinth, rolled toward +Y."""
    return Matrix.Translation((6.0, TANK_Y + 8.0, TANK_Z - 6.0)) @ kit.rot_deg(14.0, -14.0, 8.0)


def wrecked_pump_xforms() -> tuple[Matrix, Matrix]:
    """Pump poses of the destroyed variant: pump 1 toppled onto the plinth, pump 2 bent over."""
    return (
        Matrix.Translation((PUMP_XS[0] - 10.0, PUMP_Y - 24.0, PL_TOP + 12.0)) @ kit.rot_deg(-82.0, 0.0, 25.0),
        Matrix.Translation((PUMP_XS[1], PUMP_Y, PL_TOP + 4.0)) @ kit.rot_deg(-24.0, 10.0, -12.0),
    )


def add_pump_collision(label: str, xform: Matrix) -> None:
    """Solid hulls on the visible pump parts (local frame of `add_pump`) plus a movement-only
    clip hull over the whole pump incl. nozzle and hose loop, all following the pump pose."""

    def box(lo, hi):
        return [tuple(xform @ Vector((x, y, z))) for x in (lo[0], hi[0]) for y in (lo[1], hi[1]) for z in (lo[2], hi[2])]

    prop_lib.add_col_hull(f"{label}_cabinet", box((-11.0, -8.0, 0.0), (11.0, 8.0, 64.0)), surface="metal")
    prop_lib.add_col_hull(f"{label}_head", box((-13.0, -9.0, 64.0), (13.0, 9.0, 86.0)), surface="metal")
    globe = [xform @ Vector((0.0, 0.0, 95.0 + sz * 8.0)) for sz in (-1.0, 1.0)]
    for el in (-45.0, 0.0, 45.0):
        r, z = 8.0 * math.cos(math.radians(el)), 95.0 + 8.0 * math.sin(math.radians(el))
        globe += [xform @ Vector((r * math.cos(k * math.pi / 4), r * math.sin(k * math.pi / 4), z)) for k in range(8)]
    prop_lib.add_col_hull(f"{label}_globe", [tuple(p) for p in globe], surface="glass")
    prop_lib.add_col_hull(label, box((-13.0, -17.5, 0.0), (17.5, 9.0, 103.0)), surface="metal", clip=True)


def build_destroyed(accs: dict, *, lod1: bool) -> None:
    seg = 12 if lod1 else 16
    add_plinth(accs["concrete"], lod1=lod1, cracked=True)
    # Ruptured tank: east end still on its saddle, west end dropped and rolled toward +Y.
    tank_x = wreck_xform()
    add_tank(accs["tank"], accs["pipe"], tank_x, lod1=lod1, seg=seg, half=TANK_HALF - 10.0, left_cap=False)
    # inner skin (normals flipped after linking) so the torn-open end shows a hollow, scorched tank
    accs["tank_inner"] = kit.Acc(accs["tank"].name + "_inner", accs["tank"].material, units_per_tile=96.0)
    accs["tank_inner"].cyl(tank_x @ Vector((-(TANK_HALF - 10.0), 0, 0)), tank_x @ Vector((TANK_HALF - 12.0, 0, 0)), TANK_R - 1.5, seg=seg, caps=False)
    if not lod1:
        # torn petals around the open west end
        rim = tank_x @ Vector((-(TANK_HALF - 10.0), 0.0, 0.0))
        for i in range(9):
            a = 2 * math.pi * (i + 0.3 * kit.hash01(i, 1.0)) / 9
            base = tank_x @ Vector((-(TANK_HALF - 10.0), TANK_R * math.cos(a), TANK_R * math.sin(a)))
            tip = base + (base - rim).normalized() * (18.0 + 16.0 * kit.hash01(i, 2.0)) + (tank_x.to_3x3() @ Vector((-16.0 - 10.0 * kit.hash01(i, 9.0), 0.0, 0.0)))
            accs["tank"].hull([base, base + Vector((0, 0, 6.0)), tip, base + (tank_x.to_3x3() @ Vector((0.0, 0.0, 1.0))) * 2.0 + (tip - base) * 0.4 + Vector((0, 4.0, 0))])
        # blown-off end cap lying on the ground
        accs["tank"].cyl((-118.0, 74.0, 2.0), (-112.0, 70.0, 26.0), 26.0, 22.0, seg=10)
    # Pump 1 toppled onto the plinth; pump 2 bent over
    for pump_x in wrecked_pump_xforms():
        add_pump(accs["pump"], accs["dial"], accs["pipe"], accs["hose"], pump_x, lod1=lod1)
    if not lod1:
        # twisted pipe stubs and concrete rubble
        accs["pipe"].prism((-20.0, PUMP_Y + 14.0, PL_TOP + 3.0), (-60.0, PUMP_Y + 2.0, PL_TOP + 30.0), 5.0)
        accs["pipe"].prism((20.0, PUMP_Y + 14.0, PL_TOP + 3.0), (40.0, PUMP_Y + 28.0, PL_TOP + 22.0), 5.0)
        for i in range(10):
            x = -140.0 + 280.0 * kit.hash01(i, 3.0)
            y = -100.0 + 200.0 * kit.hash01(i, 4.0)
            r = 6.0 + 10.0 * kit.hash01(i, 5.0)
            z = PL_TOP if abs(x) < PL_HX - 8 and abs(y) < PL_HY - 8 else 0.0
            pts = [(x + r * (kit.hash01(i, k, 6.0) - 0.5) * 2, y + r * (kit.hash01(i, k, 7.0) - 0.5) * 2, z - 2.0 + r * kit.hash01(i, k, 8.0)) for k in range(8)]
            accs["concrete"].hull(pts)


def add_collision(*, destroyed: bool) -> None:
    kit.col_box_minmax("plinth", (-PL_HX, -PL_HY, PL_SINK), (PL_HX, PL_HY, PL_TOP - (2.0 if destroyed else 0.0)))
    if not destroyed:
        pts = []
        for x in (-TANK_HALF - 12.0, TANK_HALF + 12.0):
            for i in range(12):
                a = 2 * math.pi * i / 12
                pts.append((x, TANK_Y + TANK_R * math.cos(a), TANK_Z + TANK_R * math.sin(a)))
        prop_lib.add_col_hull("tank", pts, surface="metal")
        kit.col_box_minmax("saddles", (-TANK_HALF + 10.0, TANK_Y - 30.0, PL_TOP), (TANK_HALF - 10.0, TANK_Y + 30.0, TANK_Z - 20.0), surface="")
        for i, x in enumerate(PUMP_XS):
            kit.col_box_minmax(f"pump_{i}", (x - 13.0, PUMP_Y - 10.0, PL_TOP), (x + 13.0, PUMP_Y + 10.0, PL_TOP + 104.0), surface="metal")
    else:
        tank_x = wreck_xform()
        pts = []
        for x in (-(TANK_HALF - 10.0), TANK_HALF - 10.0 + 12.0):
            for i in range(12):
                a = 2 * math.pi * i / 12
                pts.append(tuple(tank_x @ Vector((x, TANK_R * math.cos(a), TANK_R * math.sin(a)))))
        prop_lib.add_col_hull("tank_wreck", pts, surface="metal")
        toppled_x, bent_x = wrecked_pump_xforms()
        add_pump_collision("pump_toppled", toppled_x)
        add_pump_collision("pump_bent", bent_x)


def build(manifest: dict, *, lod1: bool, destroyed: bool) -> None:
    prop_lib.reset_scene()
    accs = make_accs(manifest, "_lod1" if lod1 else "", destroyed=destroyed)
    (build_destroyed if destroyed else build_intact)(accs, lod1=lod1)
    for key, a in list(accs.items()):
        obj = a.link()
        if key == "tank_inner" and obj is not None:
            obj.data.flip_normals()
    if not lod1:
        add_collision(destroyed=destroyed)


def export_variant(manifest: dict, *, destroyed: bool, preview: bool) -> None:
    name = "depot_fuel_pumps_destroyed" if destroyed else "depot_fuel_pumps"
    out_dir = PROP_DIR.parent / name
    out_dir.mkdir(exist_ok=True)
    build(manifest, lod1=False, destroyed=destroyed)
    if preview:
        prop_lib.render_preview_sheet(out_dir / "preview.png", panel_size=384, samples=12)
    prop_lib.export_glb(out_dir / f"{name}.glb", include_collision=True)
    build(manifest, lod1=True, destroyed=destroyed)
    prop_lib.export_glb(out_dir / f"{name}_lod1.glb", include_collision=False)


def main() -> None:
    args = parse_args()
    manifest = prop_lib.load_preview_manifest(args.preview_manifest)
    if args.variant in ("intact", "both"):
        export_variant(manifest, destroyed=False, preview=not args.skip_preview)
    if args.variant in ("destroyed", "both"):
        export_variant(manifest, destroyed=True, preview=not args.skip_preview)


if __name__ == "__main__":
    main()
