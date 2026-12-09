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
    face_texs: dict[tuple[int, int], str]  # (axis 0/1/2, sign -1/+1) -> tex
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
    face_texs: dict[tuple[int, int], str] = {}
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
                    face_texs[(2, 1)] = tex
                else:
                    bot_tex = tex
                    face_texs[(2, -1)] = tex
            elif abs(n[0]) > 0.99:
                side_texs.append(tex)
                face_texs[(0, 1 if n[0] > 0 else -1)] = tex
            elif abs(n[1]) > 0.99:
                side_texs.append(tex)
                face_texs[(1, 1 if n[1] > 0 else -1)] = tex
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
        face_texs=face_texs,
        entity_class=ent_props.get("classname", ""),
        entity_targetname=ent_props.get("targetname", ""),
        is_axial=axial,
    )


# ---------------------------------------------------------------------------
# GLB bounds + exact planar face extractor (id Tech 3 Z-up)
# ---------------------------------------------------------------------------
def _read_glb_accessor(g: dict, bin_buf: bytes, acc_idx: int) -> np.ndarray | None:
    acc = g["accessors"][acc_idx]
    bv = g["bufferViews"][acc["bufferView"]]
    off = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
    ctype = acc["componentType"]
    dtype_map = {5120: np.int8, 5121: np.uint8, 5122: np.int16, 5123: np.uint16, 5125: np.uint32, 5126: np.float32}
    dt = dtype_map.get(ctype)
    if dt is None:
        return None
    type_counts = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4}
    nc = type_counts.get(acc["type"], 1)
    count = acc["count"]
    stride = bv.get("byteStride")
    if stride and stride != np.dtype(dt).itemsize * nc:
        raw = np.frombuffer(bin_buf, dtype=np.uint8, count=count * stride, offset=off).reshape(count, stride)
        return np.frombuffer(raw[:, : np.dtype(dt).itemsize * nc].tobytes(), dtype=dt).reshape(count, nc) if nc > 1 else np.frombuffer(raw[:, : np.dtype(dt).itemsize].tobytes(), dtype=dt)
    arr = np.frombuffer(bin_buf, dtype=dt, count=count * nc, offset=off)
    return arr.reshape(count, nc) if nc > 1 else arr


def inspect_glb(glb_path: Path) -> dict | None:
    if not glb_path.is_file():
        return None
    data = glb_path.read_bytes()
    if len(data) < 20 or data[:4] != b"glTF":
        return None
    jlen = struct.unpack("<I", data[12:16])[0]
    g = json.loads(data[20 : 20 + jlen])
    bin_buf = data[20 + jlen + 8 :] if len(data) > 20 + jlen + 8 else b""
    mats = [m.get("name", "") for m in g.get("materials", [])]
    all_min = np.array([1e9, 1e9, 1e9])
    all_max = np.array([-1e9, -1e9, -1e9])
    floor_boxes: list[tuple[tuple[float, float, float], tuple[float, float, float], str]] = []
    # Axis-aligned planar faces extracted from visible meshes:
    # (axis 0/1/2, sign -1/+1, plane_coord, u0, v0, u1, v1, mat_name)
    planar_faces: list[tuple[int, int, float, float, float, float, float, str]] = []

    for node in g.get("nodes", []):
        if "mesh" not in node:
            continue
        mesh = g["meshes"][node["mesh"]]
        name = node.get("name", mesh.get("name", ""))
        is_col = name.lower().startswith("col_")
        for prim in mesh.get("primitives", []):
            acc = g["accessors"][prim["attributes"]["POSITION"]]
            if "min" not in acc or "max" not in acc:
                continue
            mn, mx = acc["min"], acc["max"]
            # glTF Y-up (x, y, z) -> ET Z-up (x, -z, y)
            et_mn = np.array([mn[0], -mx[2], mn[1]], dtype=float)
            et_mx = np.array([mx[0], -mn[2], mx[1]], dtype=float)
            if not is_col:
                all_min = np.minimum(all_min, et_mn)
                all_max = np.maximum(all_max, et_mx)
                if "floor" in name.lower():
                    floor_boxes.append((tuple(et_mn), tuple(et_mx), name))
            elif "floor" in name.lower() and not floor_boxes:
                floor_boxes.append((tuple(et_mn), tuple(et_mx), name))

            if is_col or not bin_buf:
                continue
            pos = _read_glb_accessor(g, bin_buf, prim["attributes"]["POSITION"])
            if pos is None or len(pos) < 3:
                continue
            # Convert glTF Y-up -> ET Z-up: (x, -z, y)
            et_pts = np.empty_like(pos, dtype=np.float64)
            et_pts[:, 0] = pos[:, 0]
            et_pts[:, 1] = -pos[:, 2]
            et_pts[:, 2] = pos[:, 1]
            if "indices" in prim:
                idx = _read_glb_accessor(g, bin_buf, prim["indices"])
                if idx is None or len(idx) < 3:
                    continue
                tris = idx.reshape(-1, 3)
            else:
                tris = np.arange(len(et_pts) - (len(et_pts) % 3)).reshape(-1, 3)
            mi = prim.get("material")
            mname = mats[mi] if mi is not None and mi < len(mats) else name
            v0 = et_pts[tris[:, 0]]
            v1 = et_pts[tris[:, 1]]
            v2 = et_pts[tris[:, 2]]
            cross = np.cross(v1 - v0, v2 - v0)
            areas = 0.5 * np.linalg.norm(cross, axis=1)
            valid = areas > 4.0
            if not np.any(valid):
                continue
            v0, v1, v2, cross, areas = v0[valid], v1[valid], v2[valid], cross[valid], areas[valid]
            norms = cross / (2.0 * areas[:, None])
            # Group coplanar axis-aligned triangles by (axis, sign, quantized_d) and split into
            # connected spatial clusters so separate walls/window mullions on the same plane never
            # merge into one giant false-positive bounding box!
            groups: dict[tuple[int, int, int], list[tuple[float, float, float, float, float]]] = defaultdict(list)
            for k in range(len(norms)):
                nx, ny, nz = norms[k]
                ax = -1
                sgn = 0
                if abs(nz) > 0.995:
                    ax, sgn = 2, (1 if nz > 0 else -1)
                elif abs(nx) > 0.995:
                    ax, sgn = 0, (1 if nx > 0 else -1)
                elif abs(ny) > 0.995:
                    ax, sgn = 1, (1 if ny > 0 else -1)
                if ax < 0:
                    continue
                d = float((v0[k, ax] + v1[k, ax] + v2[k, ax]) / 3.0)
                u_ax, v_ax = (1, 2) if ax == 0 else ((0, 2) if ax == 1 else (0, 1))
                us = (v0[k, u_ax], v1[k, u_ax], v2[k, u_ax])
                ws = (v0[k, v_ax], v1[k, v_ax], v2[k, v_ax])
                groups[(ax, sgn, int(round(d * 2.0)))].append(
                    (d, float(min(us)), float(min(ws)), float(max(us)), float(max(ws)))
                )
            for (ax, sgn, _qd), rects in groups.items():
                # Merge touching/overlapping rectangles only (tolerance 1.0 u)
                merged: list[list[float]] = []
                for d, u0, w0, u1, w1 in rects:
                    merged.append([d, u0, w0, u1, w1])
                changed = True
                while changed:
                    changed = False
                    out: list[list[float]] = []
                    for r in merged:
                        hit = False
                        for o in out:
                            if (
                                r[1] <= o[3] + 1.0 and r[3] >= o[1] - 1.0
                                and r[2] <= o[4] + 1.0 and r[4] >= o[2] - 1.0
                            ):
                                nu0, nw0 = min(o[1], r[1]), min(o[2], r[2])
                                nu1, nw1 = max(o[3], r[3]), max(o[4], r[4])
                                area_sum = (o[3] - o[1]) * (o[4] - o[2]) + (r[3] - r[1]) * (r[4] - r[2])
                                area_new = (nu1 - nu0) * (nw1 - nw0)
                                # Never collapse an L-shape or hollow balcony railing loop into a filled rectangle
                                if area_new <= area_sum * 1.15 + 4.0:
                                    o[0] = 0.5 * (o[0] + r[0])
                                    o[1], o[2], o[3], o[4] = nu0, nw0, nu1, nw1
                                    hit = True
                                    changed = True
                                    break
                        if not hit:
                            out.append(r)
                    merged = out
                for d, u0, w0, u1, w1 in merged:
                    # Skip bottom -Z footprints at local z == 0 (hidden undersides sitting on floor)
                    if ax == 2 and sgn == -1 and abs(d) < 0.5:
                        continue
                    if (u1 - u0) * (w1 - w0) >= 48.0:
                        planar_faces.append((ax, sgn, d, u0, w0, u1, w1, f"{glb_path.name}:{mname}"))

    return {
        "materials": mats,
        "mins": tuple(all_min) if all_min[0] < 1e8 else (0.0, 0.0, 0.0),
        "maxs": tuple(all_max) if all_max[0] > -1e8 else (0.0, 0.0, 0.0),
        "floor_boxes": floor_boxes,
        "planar_faces": planar_faces,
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

    # ---- 2. Full 6-face coplanar Z-fighting detector (brush-vs-brush, brush-vs-GLB, GLB-vs-GLB) ----
    # Each entry: (axis 0/1/2, sign -1/+1, plane_coord, u0, v0, u1, v1, label, owner_id)
    faces: list[tuple[int, int, float, float, float, float, float, str, str]] = []
    # Include worldspawn AND visible solid inline brushes (func_door, func_static, func_explosive)
    visible_brushes = [
        b for b in brushes
        if b.entity_class in ("worldspawn", "func_door", "func_static", "func_explosive")
        and not b.top_tex.startswith("textures/common/")
    ]
    for b_idx, b in enumerate(visible_brushes):
        if not b.is_axial:
            continue
        owner = f"brush:{b_idx}:{b.entity_class}"
        x0, y0, z0 = b.mins
        x1, y1, z1 = b.maxs
        for (ax, sgn), (d, u0, v0, u1, v1) in (
            ((0, -1), (x0, y0, z0, y1, z1)),
            ((0,  1), (x1, y0, z0, y1, z1)),
            ((1, -1), (y0, x0, z0, x1, z1)),
            ((1,  1), (y1, x0, z0, x1, z1)),
            ((2, -1), (z0, x0, y0, x1, y1)),
            ((2,  1), (z1, x0, y0, x1, y1)),
        ):
            tex = b.face_texs.get((ax, sgn), b.top_tex)
            if "common/" in tex.lower() or "liquids" in tex.lower():
                continue
            if (u1 - u0) * (v1 - v0) >= 32.0:
                faces.append((ax, sgn, d, u0, v0, u1, v1, tex, owner))

    glb_cache: dict[str, dict | None] = {}
    placed_props: list[tuple[str, tuple[float, float, float], float, dict]] = []
    for p_idx, ent in enumerate(entities):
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
        # Transform axis-aligned GLB planar faces for 90-degree yaw placements (and +Z/-Z for any yaw)
        yaw_mod = round(yaw) % 360
        is_cardinal_yaw = min(abs(yaw_mod % 90), 90 - abs(yaw_mod % 90)) < 1.0
        owner = f"glb:{p_idx}:{Path(model).name}"
        for ax, sgn, d, u0, v0, u1, v1, label in info["planar_faces"]:
            if ax == 2:
                wmn, wmx = transform_aabb_yaw((u0, v0, d), (u1, v1, d), orig, yaw)
                faces.append((2, sgn, wmn[2], wmn[0], wmn[1], wmx[0], wmx[1], label, owner))
            elif is_cardinal_yaw:
                # Reconstruct local rectangle corners and rotate by yaw
                if ax == 0:
                    c0, c1 = (d, u0, v0), (d, u1, v1)
                    lnorm = (sgn, 0, 0)
                else:
                    c0, c1 = (u0, d, v0), (u1, d, v1)
                    lnorm = (0, sgn, 0)
                a = math.radians(yaw)
                ca, sa = round(math.cos(a)), round(math.sin(a))
                wnx = int(round(lnorm[0] * ca - lnorm[1] * sa))
                wny = int(round(lnorm[0] * sa + lnorm[1] * ca))
                wax = 0 if abs(wnx) == 1 else 1
                wsgn = wnx if wax == 0 else wny
                wmn, wmx = transform_aabb_yaw(c0, c1, orig, yaw)
                if wax == 0:
                    faces.append((0, wsgn, wmn[0], wmn[1], wmn[2], wmx[1], wmx[2], label, owner))
                else:
                    faces.append((1, wsgn, wmn[1], wmn[0], wmn[2], wmx[0], wmx[2], label, owner))

    buckets: dict[tuple[int, int, int], list[int]] = defaultdict(list)
    for idx, f in enumerate(faces):
        ax, sgn, d = f[0], f[1], f[2]
        bd = int(round(d / 2.0))
        for dd in (-1, 0, 1):
            buckets[(ax, sgn, bd + dd)].append(idx)

    seen_pairs: set[tuple[int, int]] = set()
    zfight_hits: list[str] = []
    axis_name = {0: "X", 1: "Y", 2: "Z"}
    for idxs in buckets.values():
        n = len(idxs)
        for ii in range(n):
            i = idxs[ii]
            fi = faces[i]
            for jj in range(ii + 1, n):
                j = idxs[jj]
                if i == j or fi[8] == faces[j][8]:
                    continue
                pair = (min(i, j), max(i, j))
                if pair in seen_pairs:
                    continue
                fj = faces[j]
                if abs(fi[2] - fj[2]) > 0.75:
                    continue
                area = overlap_area_2d((fi[3], fi[4]), (fi[5], fi[6]), (fj[3], fj[4]), (fj[5], fj[6]))
                if area < 64.0:
                    continue
                seen_pairs.add(pair)
                # Ignore identical-material butt-jointed worldspawn brushes only if different owners don't overlap
                # Wait: two distinct brushes or a brush+GLB sharing the exact same outward face WILL Z-fight
                # whenever UVs or textures differ! Flag ALL brush-vs-GLB, GLB-vs-GLB, and differing-tex or
                # large (>256 u^2) brush-vs-brush coplanar overlaps!
                is_diff = (fi[7] != fj[7]) or (fi[8].split(":")[0] != fj[8].split(":")[0]) or (
                    fi[8].startswith("glb:") and fj[8].startswith("glb:")
                )
                if is_diff or area >= 256.0:
                    cu = 0.5 * (max(fi[3], fj[3]) + min(fi[5], fj[5]))
                    cv = 0.5 * (max(fi[4], fj[4]) + min(fi[6], fj[6]))
                    sign_ch = "+" if fi[1] > 0 else "-"
                    zfight_hits.append(
                        f"{sign_ch}{axis_name[fi[0]]}={fi[2]:.1f}/{fj[2]:.1f} ({cu:.0f},{cv:.0f}) "
                        f"area={area:.0f}u^2: {fi[7]} vs {fj[7]}"
                    )
    if zfight_hits:
        sample = "; ".join(zfight_hits[:12])
        errors.append(
            f"[COPLANAR_ZFIGHT] {len(zfight_hits)} coplanar face overlap(s) (Z-fighting / flickering): {sample}"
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

    # ---- 6. Subterranean arched GLB vault sky-leak / unenclosed casing check ----
    # Terrain heightfields are single-sided (backface-culled from underneath). Every buried arched
    # `tunnel_vault_*` / `cave_drift_*` GLB segment must be completely enclosed above & on both
    # sides by solid worldspawn brushwork so rectangular chamber doorways / spandrel corners NEVER
    # leak line-of-sight to the sky above the curved vault exterior!
    for model, orig, yaw, info in placed_props:
        lower = model.lower()
        if not any(k in lower for k in ("tunnel_vault_", "cave_drift_")):
            continue
        wmn, wmx = transform_aabb_yaw(info["mins"], info["maxs"], orig, yaw)
        cx, cy = 0.5 * (wmn[0] + wmx[0]), 0.5 * (wmn[1] + wmx[1])
        z_crown = wmx[2]
        # Verify solid worldspawn roof spans over the entire vault footprint (both ends + center)
        uncovered_pts = []
        for tx in (wmn[0] + 16.0, cx, wmx[0] - 16.0):
            for ty in (wmn[1] + 16.0, cy, wmx[1] - 16.0):
                has_roof = any(
                    b.mins[0] <= tx + 1.0 and b.maxs[0] >= tx - 1.0
                    and b.mins[1] <= ty + 1.0 and b.maxs[1] >= ty - 1.0
                    and b.mins[2] >= z_crown - 12.0 and b.mins[2] <= z_crown + 48.0
                    for b in ws_brushes
                )
                if not has_roof:
                    uncovered_pts.append((round(tx), round(ty)))
        if uncovered_pts:
            errors.append(
                f"[TUNNEL_SKY_LEAK] '{Path(model).name}' at ({orig[0]:.0f},{orig[1]:.0f},{orig[2]:.0f}) "
                f"is not fully enclosed by a solid worldspawn roof casing above Z={z_crown:.0f} "
                f"(uncovered at {uncovered_pts[:3]}): spandrel corners will leak straight to open sky!"
            )

    # ---- 7. Terrain heightfield vs GLB building/prop & worldspawn brush surface grazing / poke-through ----
    # Samples the actual heightfield across every +Z planar face of buildings/props and brushes
    # (outside func_terrain_cutout cells). Flags:
    #   * [TERRAIN_ZFIGHT]: a visible +Z slab/apron/floor grazes the terrain (|face_z - tz| < 2.5 u)
    #   * [TERRAIN_THROUGH_FLOOR]: terrain pokes through a building's raised floor or apron (tz > face_z + 2.5 u)
    def in_cutout(px: float, py: float) -> bool:
        return any(sx0 - 4 <= px <= sx1 + 4 and sy0 - 4 <= py <= sy1 + 4 for _, sx0, sy0, sx1, sy1, _, _ in cutout_rects)

    terrain_zfight_hits: list[str] = []
    terrain_poke_hits: list[str] = []

    # Check placed building & landmark GLBs
    for model, orig, yaw, info in placed_props:
        lower = model.lower()
        if any(k in lower for k in ("foliage/", "tunnels/", "skybox")):
            continue
        is_building = "/buildings/" in lower
        # Collect visible +Z faces in the lowest 40 u above model origin (pavements, foundations, ground floors)
        for ax, sgn, d, u0, v0, u1, v1, label in info["planar_faces"]:
            if ax != 2 or sgn != 1:
                continue
            if d < -2.0 or d > 36.0:
                continue
            # Skip hidden foundation tops strictly beneath a raised veranda/floor (e.g. hospital_ward z=0 under z=24 floor)
            has_covering_floor_above = any(
                oax == 2 and osgn == 1 and od > d + 6.0 and od <= 40.0
                and ou0 <= u0 + 4.0 and ou1 >= u1 - 4.0 and ov0 <= v0 + 4.0 and ov1 >= v1 - 4.0
                for oax, osgn, od, ou0, ov0, ou1, ov1, _ in info["planar_faces"]
            )
            if has_covering_floor_above:
                continue
            wmn, wmx = transform_aabb_yaw((u0, v0, d), (u1, v1, d), orig, yaw)
            face_z = wmn[2]
            sx_len = wmx[0] - wmn[0]
            sy_len = wmx[1] - wmn[1]
            if sx_len * sy_len < 512.0:
                continue
            nx = max(3, min(11, int(sx_len / 48.0) + 1))
            ny = max(3, min(11, int(sy_len / 48.0) + 1))
            graze = 0
            poke = 0
            max_poke_tz = -1e9
            for px in np.linspace(wmn[0] + 6.0, wmx[0] - 6.0, nx):
                for py in np.linspace(wmn[1] + 6.0, wmx[1] - 6.0, ny):
                    if in_cutout(float(px), float(py)):
                        continue
                    tz = terrain.sample(float(px), float(py))
                    if tz is None:
                        continue
                    diff = tz - face_z
                    if abs(diff) < 2.5:
                        graze += 1
                    elif diff >= 2.5 and is_building:
                        poke += 1
                        max_poke_tz = max(max_poke_tz, tz)
            if poke >= 2:
                terrain_poke_hits.append(
                    f"{Path(model).name} at ({orig[0]:.0f},{orig[1]:.0f},{orig[2]:.0f}) "
                    f"face_z={face_z:.1f} (local +{d:.1f}) buried by terrain up to {max_poke_tz:.1f} ({poke} pts)"
                )
            elif graze >= 2:
                terrain_zfight_hits.append(
                    f"{Path(model).name} at ({orig[0]:.0f},{orig[1]:.0f},{orig[2]:.0f}) "
                    f"face_z={face_z:.1f} (local +{d:.1f}) grazes terrain within 2.5u ({graze} pts)"
                )

    if terrain_poke_hits:
        errors.append(
            f"[TERRAIN_THROUGH_FLOOR] {len(terrain_poke_hits)} building floor/apron surface(s) penetrated by terrain: "
            + "; ".join(terrain_poke_hits[:8])
        )
    if terrain_zfight_hits:
        errors.append(
            f"[TERRAIN_ZFIGHT] {len(terrain_zfight_hits)} building/prop slab surface(s) coplanar/grazing terrain: "
            + "; ".join(terrain_zfight_hits[:8])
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
