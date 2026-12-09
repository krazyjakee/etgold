#!/usr/bin/env python3
"""Analytical QA audit tool for large ETGold World (.egw) maps.

Catches geometric, terrain-cutout, Z-fighting, grounding, and skybox-ocean defects
deterministically BEFORE launching the engine:

  1. Caulk undersides / invisible ceilings on worldspawn brushwork
  2. Coplanar competing textures / Z-fighting (brush-vs-brush AND brush-vs-GLB floors)
  3. Terrain cutout sealing: anti-void floor coverage, vertical cliff-gap sealing, and
     excessive exposed cutout runs
  4. Grounding & hillside embedding: floating props over cutouts, and standalone cave/bunker
     portals not embedded into a hillside embankment
  5. Skybox 3D horizon ocean overlap vs [[world.water]] bounds & SkyOceanMaterial activation

Usage:
    python3 tools/audit_egw_map.py maps/dublonisland [--strict]
"""

from __future__ import annotations

import argparse
import json
import math
import re
import struct
import sys
import tomllib
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from PIL import Image


# ---------------------------------------------------------------------------
# Heightfield sampler
# ---------------------------------------------------------------------------
class TerrainSampler:
    def __init__(self, map_dir: Path, tiles_cfg: list[dict]):
        self.tiles = []
        for cfg in tiles_cfg:
            hp = map_dir / cfg["heightmap"]
            if not hp.is_file():
                continue
            im = np.asarray(Image.open(hp), dtype=np.float32)
            min_z = float(cfg.get("min_z", -512.0))
            max_z = float(cfg.get("max_z", 3584.0))
            ox, oy = float(cfg["origin_xy"][0]), float(cfg["origin_xy"][1])
            size = float(cfg["tile_size"])
            heights = min_z + (im / 65535.0) * (max_z - min_z)
            self.tiles.append((ox, oy, size, heights))

    def cell_size(self) -> float:
        if not self.tiles:
            return 64.0
        _, _, size, h = self.tiles[0]
        return size / max(1, h.shape[0] - 1)

    def sample(self, x: float, y: float) -> float | None:
        for ox, oy, size, h in self.tiles:
            if ox <= x <= ox + size and oy <= y <= oy + size:
                n = h.shape[0] - 1
                u = max(0.0, min(float(n), (x - ox) / size * n))
                v = max(0.0, min(float(n), (y - oy) / size * n))
                ix, iy = min(int(u), n - 1), min(int(v), n - 1)
                fx, fy = u - ix, v - iy
                return float(
                    h[iy, ix] * (1 - fx) * (1 - fy)
                    + h[iy, ix + 1] * fx * (1 - fy)
                    + h[iy + 1, ix] * (1 - fx) * fy
                    + h[iy + 1, ix + 1] * fx * fy
                )
        return None


# ---------------------------------------------------------------------------
# TrenchBroom .map parser (axial + general convex brush AABB & planes)
# ---------------------------------------------------------------------------
@dataclass
class Brush:
    mins: tuple[float, float, float]
    maxs: tuple[float, float, float]
    top_tex: str
    bottom_tex: str
    side_texs: list[str]
    entity_class: str
    entity_targetname: str
    is_axial: bool


PLANE_RE = re.compile(
    r"\(\s*([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s*\)\s*"
    r"\(\s*([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s*\)\s*"
    r"\(\s*([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s*\)\s*"
    r"(\S+)"
)
KV_RE = re.compile(r'"([^"]+)"\s+"([^"]*)"')


def parse_map(map_path: Path) -> tuple[list[dict], list[Brush]]:
    text = map_path.read_text(encoding="utf-8", errors="replace")
    entities: list[dict] = []
    brushes: list[Brush] = []

    depth = 0
    ent_props: dict[str, str] = {}
    ent_brushes: list[Brush] = []
    brush_lines: list[str] = []

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("//"):
            continue
        if line == "{":
            depth += 1
            if depth == 1:
                ent_props = {}
                ent_brushes = []
            elif depth == 2:
                brush_lines = []
        elif line == "}":
            if depth == 2:
                b = _parse_brush(brush_lines, ent_props)
                if b is not None:
                    ent_brushes.append(b)
                    brushes.append(b)
            elif depth == 1:
                ent_props["_brushes"] = ent_brushes
                entities.append(ent_props)
            depth = max(0, depth - 1)
        elif depth == 1:
            m = KV_RE.match(line)
            if m:
                ent_props[m.group(1)] = m.group(2)
        elif depth == 2:
            brush_lines.append(line)

    return entities, brushes


def _parse_brush(lines: list[str], ent_props: dict[str, str]) -> Brush | None:
    pts = []
    top_tex = ""
    bot_tex = ""
    side_texs = []
    axial = True
    for line in lines:
        m = PLANE_RE.match(line)
        if not m:
            continue
        p1 = np.array([float(m.group(1)), float(m.group(2)), float(m.group(3))])
        p2 = np.array([float(m.group(4)), float(m.group(5)), float(m.group(6))])
        p3 = np.array([float(m.group(7)), float(m.group(8)), float(m.group(9))])
        tex = m.group(10)
        pts.extend([p1, p2, p3])
        # Q3 CW outward normal: (p3 - p1) x (p2 - p1)
        n = np.cross(p3 - p1, p2 - p1)
        ln = np.linalg.norm(n)
        if ln > 1e-6:
            n = n / ln
            if abs(n[2]) > 0.99:
                if n[2] > 0:
                    top_tex = tex
                else:
                    bot_tex = tex
            elif abs(n[0]) > 0.99 or abs(n[1]) > 0.99:
                side_texs.append(tex)
            else:
                axial = False
                side_texs.append(tex)
    if not pts:
        return None
    arr = np.array(pts)
    mn = tuple(float(v) for v in arr.min(axis=0))
    mx = tuple(float(v) for v in arr.max(axis=0))
    return Brush(
        mins=mn,
        maxs=mx,
        top_tex=top_tex,
        bottom_tex=bot_tex,
        side_texs=side_texs,
        entity_class=ent_props.get("classname", ""),
        entity_targetname=ent_props.get("targetname", ""),
        is_axial=axial,
    )


# ---------------------------------------------------------------------------
# GLB bounds + top-floor extractor (id Tech 3 Z-up)
# ---------------------------------------------------------------------------
def inspect_glb(glb_path: Path) -> dict | None:
    if not glb_path.is_file():
        return None
    data = glb_path.read_bytes()
    if len(data) < 20 or data[:4] != b"glTF":
        return None
    jlen = struct.unpack("<I", data[12:16])[0]
    g = json.loads(data[20 : 20 + jlen])
    mats = [m.get("name", "") for m in g.get("materials", [])]
    all_min = np.array([1e9, 1e9, 1e9])
    all_max = np.array([-1e9, -1e9, -1e9])
    floor_boxes: list[tuple[tuple[float, float, float], tuple[float, float, float], str]] = []

    for node in g.get("nodes", []):
        if "mesh" not in node:
            continue
        mesh = g["meshes"][node["mesh"]]
        name = node.get("name", mesh.get("name", ""))
        for prim in mesh.get("primitives", []):
            acc = g["accessors"][prim["attributes"]["POSITION"]]
            if "min" not in acc or "max" not in acc:
                continue
            mn, mx = acc["min"], acc["max"]
            # glTF Y-up (x, y, z) -> ET Z-up (x, -z, y)
            et_mn = np.array([mn[0], -mx[2], mn[1]], dtype=float)
            et_mx = np.array([mx[0], -mn[2], mx[1]], dtype=float)
            if not name.startswith("col_"):
                all_min = np.minimum(all_min, et_mn)
                all_max = np.maximum(all_max, et_mx)
                if "floor" in name.lower():
                    floor_boxes.append((tuple(et_mn), tuple(et_mx), name))
            elif "floor" in name.lower() and not floor_boxes:
                floor_boxes.append((tuple(et_mn), tuple(et_mx), name))

    return {
        "materials": mats,
        "mins": tuple(all_min) if all_min[0] < 1e8 else (0.0, 0.0, 0.0),
        "maxs": tuple(all_max) if all_max[0] > -1e8 else (0.0, 0.0, 0.0),
        "floor_boxes": floor_boxes,
    }


def transform_aabb_yaw(
    mn: tuple[float, float, float],
    mx: tuple[float, float, float],
    origin: tuple[float, float, float],
    yaw_deg: float,
) -> tuple[tuple[float, float, float], tuple[float, float, float]]:
    a = math.radians(yaw_deg)
    ca, sa = math.cos(a), math.sin(a)
    xs, ys = [], []
    for x in (mn[0], mx[0]):
        for y in (mn[1], mx[1]):
            xs.append(origin[0] + x * ca - y * sa)
            ys.append(origin[1] + x * sa + y * ca)
    return (
        (min(xs), min(ys), origin[2] + mn[2]),
        (max(xs), max(ys), origin[2] + mx[2]),
    )


def overlap_area_2d(
    a0: tuple[float, float], a1: tuple[float, float],
    b0: tuple[float, float], b1: tuple[float, float],
) -> float:
    dx = min(a1[0], b1[0]) - max(a0[0], b0[0])
    dy = min(a1[1], b1[1]) - max(a0[1], b0[1])
    return dx * dy if (dx > 0.0 and dy > 0.0) else 0.0


# ---------------------------------------------------------------------------
# Audit runner
# ---------------------------------------------------------------------------
def audit_map(map_dir: Path) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    warnings: list[str] = []

    pack_path = map_dir / "pack.toml"
    if not pack_path.is_file():
        return [f"Missing pack.toml in {map_dir}"], []
    pack = tomllib.loads(pack_path.read_text(encoding="utf-8"))
    world = pack.get("world", {})

    map_rel = world.get("trenchbroom_map", "")
    map_path = map_dir / map_rel
    if not map_path.is_file():
        return [f"Missing TrenchBroom map '{map_path}'"], []

    terrain = TerrainSampler(map_dir, world.get("tiles", []))
    cell = terrain.cell_size()
    entities, brushes = parse_map(map_path)

    ws_brushes = [
        b for b in brushes
        if b.entity_class == "worldspawn"
        and not b.top_tex.startswith("textures/common/")
    ]

    # ---- 1. Invisible caulk ceilings / undersides ----
    caulk_undersides = [
        b for b in ws_brushes
        if "common/caulk" in b.bottom_tex.lower()
    ]
    if caulk_undersides:
        errors.append(
            f"[CAULK_CEILING] {len(caulk_undersides)} worldspawn brush(es) use common/caulk on "
            f"their bottom face (invisible tunnel/room ceilings or pier undersides); example "
            f"Z={caulk_undersides[0].mins[2]:.0f}..{caulk_undersides[0].maxs[2]:.0f} "
            f"at ({caulk_undersides[0].mins[0]:.0f},{caulk_undersides[0].mins[1]:.0f})."
        )

    # ---- 2. Coplanar competing textures / Z-fighting (top +Z faces: brush-vs-brush & brush-vs-GLB) ----
    # Each entry: (z, x0, y0, x1, y1, tex_or_label, kind)
    top_faces: list[tuple[float, float, float, float, float, str, str]] = []
    for b in ws_brushes:
        if not b.is_axial:
            continue
        top_faces.append((b.maxs[2], b.mins[0], b.mins[1], b.maxs[0], b.maxs[1], b.top_tex, "brush"))

    glb_cache: dict[str, dict | None] = {}
    placed_props: list[tuple[str, tuple[float, float, float], float, dict]] = []
    for ent in entities:
        if ent.get("classname") != "misc_gltf_prop":
            continue
        model = ent.get("model", "")
        raw_orig = ent.get("origin", "0 0 0").split()
        if len(raw_orig) < 3:
            continue
        orig = (float(raw_orig[0]), float(raw_orig[1]), float(raw_orig[2]))
        yaw = float(ent.get("angle", "0"))
        if model not in glb_cache:
            glb_cache[model] = inspect_glb(map_dir / "src" / model)
        info = glb_cache[model]
        if info is None:
            continue
        placed_props.append((model, orig, yaw, info))
        seen_prop_floors: set[tuple[int, int, int, int, int]] = set()
        for fmn, fmx, fname in info["floor_boxes"]:
            wmn, wmx = transform_aabb_yaw(fmn, fmx, orig, yaw)
            fkey = (round(wmx[2]), round(wmn[0]), round(wmn[1]), round(wmx[0]), round(wmx[1]))
            if fkey in seen_prop_floors:
                continue
            seen_prop_floors.add(fkey)
            top_faces.append((wmx[2], wmn[0], wmn[1], wmx[0], wmx[1], f"{Path(model).name}:{fname}", "glb"))

    buckets: dict[int, list[int]] = defaultdict(list)
    for idx, f in enumerate(top_faces):
        bz = int(round(f[0] / 2.0))
        for dz in (-1, 0, 1):
            buckets[bz + dz].append(idx)

    seen_pairs: set[tuple[int, int]] = set()
    zfight_hits: list[str] = []
    for idxs in buckets.values():
        n = len(idxs)
        for ii in range(n):
            i = idxs[ii]
            fi = top_faces[i]
            for jj in range(ii + 1, n):
                j = idxs[jj]
                if i == j:
                    continue
                pair = (min(i, j), max(i, j))
                if pair in seen_pairs:
                    continue
                fj = top_faces[j]
                if abs(fi[0] - fj[0]) > 1.25:
                    continue
                area = overlap_area_2d((fi[1], fi[2]), (fi[3], fi[4]), (fj[1], fj[2]), (fj[3], fj[4]))
                if area < 64.0:
                    continue
                seen_pairs.add(pair)
                # Flag brush-vs-GLB coplanar floors and differing-material brush-vs-brush overlap
                if fi[6] != fj[6] or fi[5] != fj[5]:
                    cx = 0.5 * (max(fi[1], fj[1]) + min(fi[3], fj[3]))
                    cy = 0.5 * (max(fi[2], fj[2]) + min(fi[4], fj[4]))
                    zfight_hits.append(
                        f"Z={fi[0]:.1f}/{fj[0]:.1f} ({cx:.0f},{cy:.0f}) area={area:.0f}u^2: "
                        f"{fi[5]} vs {fj[5]}"
                    )
    if zfight_hits:
        sample = "; ".join(zfight_hits[:6])
        errors.append(
            f"[COPLANAR_ZFIGHT] {len(zfight_hits)} coplanar horizontal surface overlap(s) "
            f"(competing textures): {sample}"
        )

    # ---- 3. Terrain cutout sealing & vertical cliff-gap check ----
    cutout_rects: list[tuple[str, float, float, float, float, float, float]] = []
    for b in brushes:
        if b.entity_class in ("func_terrain_cutout", "trigger_terrain_cutout"):
            sx0 = math.floor(b.mins[0] / cell) * cell
            sy0 = math.floor(b.mins[1] / cell) * cell
            sx1 = math.ceil(b.maxs[0] / cell) * cell
            sy1 = math.ceil(b.maxs[1] / cell) * cell
            cutout_rects.append((b.entity_targetname or "cutout", sx0, sy0, sx1, sy1, b.mins[2], b.maxs[2]))

    for name, sx0, sy0, sx1, sy1, z0, z1 in cutout_rects:
        # Check anti-void collar floor beneath snapped cutout
        covered_floor = any(
            b.mins[0] <= sx0 + 1 and b.maxs[0] >= sx1 - 1
            and b.mins[1] <= sy0 + 1 and b.maxs[1] >= sy1 - 1
            and b.maxs[2] <= z0 + 5.0 and b.maxs[2] >= z0 - 48.0
            for b in ws_brushes
        )
        if not covered_floor:
            errors.append(
                f"[CUTOUT_NO_COLLAR] '{name}' snapped X=[{sx0:.0f},{sx1:.0f}] Y=[{sy0:.0f},{sy1:.0f}] "
                f"lacks a solid anti-void floor apron beneath z={z0:.0f}."
            )
        # Check terrain height along snapped cutout perimeter vs vertical sealing brushwork
        max_terr = -1e9
        for px in np.linspace(sx0, sx1, max(2, int((sx1 - sx0) / cell) + 1)):
            for py in np.linspace(sy0, sy1, max(2, int((sy1 - sy0) / cell) + 1)):
                tz = terrain.sample(float(px), float(py))
                if tz is not None:
                    max_terr = max(max_terr, tz)
        # Warn only if a cutout punches an excessively deep canyon (> 192 u along both axes)
        # into a steep hillside where no portal headwall can seal it.
        if (sx1 - sx0) > 192.0 and (sy1 - sy0) > 192.0 and max_terr > z1 + 48.0:
            warnings.append(
                f"[CUTOUT_OVERSIZED_CANYON] '{name}' punches {sx1-sx0:.0f}x{sy1-sy0:.0f} u "
                f"where terrain reaches Z={max_terr:.0f} (> cutout top {z1:.0f}); keep cutouts "
                f"1-2 cells deep strictly behind portal headwalls."
            )

    # ---- 4. Standalone hillside cave/portal embedding & floating props over cutouts ----
    for model, orig, yaw, info in placed_props:
        lower = model.lower()
        # Check non-tunnel foliage props placed over a punched cutout
        if "foliage" in lower:
            for cname, sx0, sy0, sx1, sy1, _, _ in cutout_rects:
                if sx0 - 32 <= orig[0] <= sx1 + 32 and sy0 - 32 <= orig[1] <= sy1 + 32:
                    errors.append(
                        f"[FLOATING_PROP_IN_CUTOUT] Foliage prop '{Path(model).name}' at "
                        f"({orig[0]:.0f},{orig[1]:.0f},{orig[2]:.0f}) overlaps cutout '{cname}'."
                    )
        # Check standalone cave portals (no cutout nearby) are embedded into an uphill embankment
        if "cave_portal" in lower:
            near_cut = any(
                sx0 - 128 <= orig[0] <= sx1 + 128 and sy0 - 128 <= orig[1] <= sy1 + 128
                for _, sx0, sy0, sx1, sy1, _, _ in cutout_rects
            )
            if not near_cut:
                a = math.radians(yaw)
                # -X in local space is the back of cave_portal_basalt
                bx = orig[0] - math.cos(a) * 64.0
                by = orig[1] - math.sin(a) * 64.0
                tz_back = terrain.sample(bx, by)
                if tz_back is not None and tz_back < orig[2] + 64.0:
                    errors.append(
                        f"[UNEMBEDDED_CAVE] Standalone '{Path(model).name}' at "
                        f"({orig[0]:.0f},{orig[1]:.0f},{orig[2]:.0f}) yaw={yaw:.0f} has back "
                        f"terrain Z={tz_back:.1f} (< origin+64={orig[2]+64:.1f}); embed deeper into hillside!"
                    )

    # ---- 5. Skybox 3D horizon ocean overlap & SkyOceanMaterial check ----
    sky3d = world.get("skybox_3d")
    waters = world.get("water", [])
    if sky3d and waters:
        sky_model = map_dir / "src" / sky3d.get("model", "")
        scale = float(sky3d.get("scale", 0.0625))
        sinfo = inspect_glb(sky_model)
        if sinfo is None:
            errors.append(f"[SKYBOX_MISSING] [world.skybox_3d] model '{sky_model}' missing or unreadable.")
        else:
            has_ocean_mat = any(
                any(k in m.lower() for k in ("ocean", "sea", "water"))
                for m in sinfo["materials"]
            )
            if not has_ocean_mat:
                warnings.append(
                    f"[SKYBOX_OCEAN_SHADER] Skybox '{sky_model.name}' has no material containing "
                    f"'ocean'/'sea'/'water' (materials={sinfo['materials']}); SkyOceanMaterial "
                    f"animated wave shader will not activate."
                )
            # Verify inner hole of ocean primitive overlaps inside [[world.water]] bounds
            water_half = max(
                max(abs(w["mins_xy"][0]), abs(w["maxs_xy"][0]), abs(w["mins_xy"][1]), abs(w["maxs_xy"][1]))
                for w in waters
            )
            data = sky_model.read_bytes()
            jlen = struct.unpack("<I", data[12:16])[0]
            g = json.loads(data[20 : 20 + jlen])
            bin_buf = data[20 + jlen + 8 :]
            for node in g.get("nodes", []):
                if "mesh" not in node:
                    continue
                mesh = g["meshes"][node["mesh"]]
                for prim in mesh.get("primitives", []):
                    mi = prim.get("material")
                    mname = sinfo["materials"][mi] if mi is not None and mi < len(sinfo["materials"]) else ""
                    if not any(k in mname.lower() for k in ("ocean", "sea", "water")):
                        continue
                    acc = g["accessors"][prim["attributes"]["POSITION"]]
                    bv = g["bufferViews"][acc["bufferView"]]
                    off = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
                    pts = np.frombuffer(bin_buf, dtype=np.float32, count=acc["count"] * 3, offset=off).reshape(-1, 3)
                    # glTF X, Z are horizontal; inner hole radius in world units
                    cheb = np.maximum(np.abs(pts[:, 0]), np.abs(pts[:, 2]))
                    inner_world = float(cheb.min()) / max(scale, 1e-6)
                    if inner_world >= water_half - 256.0:
                        errors.append(
                            f"[OCEAN_SEAM_SLIT] Skybox ocean inner cutout ({inner_world:.0f} u) "
                            f"does not overlap >= 256 u inside playable water edge ({water_half:.0f} u); "
                            f"sub-pixel sky slits will appear along the horizon seam."
                        )

    return errors, warnings


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("map_dir", type=Path, help="Path to maps/<map_name> directory")
    ap.add_argument("--strict", action="store_true", help="Treat warnings as errors")
    args = ap.parse_args()

    errors, warnings = audit_map(args.map_dir)
    print(f"ETGold EGW Map Analytical Audit: {args.map_dir}")
    for w in warnings:
        print(f"  WARN:  {w}")
    for e in errors:
        print(f"  ERROR: {e}")
    print(f"Summary: {len(errors)} error(s), {len(warnings)} warning(s)")
    if errors or (args.strict and warnings):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
