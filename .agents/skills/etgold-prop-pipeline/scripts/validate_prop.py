#!/usr/bin/env python3
"""Validate an ETGold prop directory (`prop.toml`, `<prop>.glb`, optional `<prop>_lod1.glb`).

Checks:
1. Binary glTF 2.0 format, no external URIs, no Draco/meshopt/sparse/animations/skins.
2. `GlbLimits::runtime_prop()` caps (file size, vertices, indices, primitives, nodes, images).
3. Copyright guard: VFS-referenced stock/HD materials (`textures/...`, `models/...`) MUST NOT
   embed image bytes in `.glb`.
4. `col_*` collision rules: valid surface keywords, convex-hull input vertex counts (<= 64),
   extents in [0.5, 16384], LOD1 contains zero `col_*` nodes.
   See-through guard (needs numpy): a solid `col_*` hull (not `col_clip_*`) must hug visible
   geometry. Random rays through the hull that cross no drawable triangle measure its "air"
   fraction; > SEE_THROUGH_WARN warns and > SEE_THROUGH_ERROR fails, because solid hulls stop
   bullets, impact marks and the server's line of sight where players see through the prop.
   Use `col_clip_*` (movement-only) for the coarse volume plus thin solid pieces on the parts.
5. Coordinate bounds converted to id Tech 3 Z-up (`(x, y, z) -> (x, -z, y)`), ground alignment.
"""

from __future__ import annotations

import argparse
import io
import json
import math
import struct
import sys
import tomllib
from pathlib import Path
from typing import Any

# Mirror crates/etgold-models/src/glb.rs (`GlbLimits::runtime_prop`)
MAX_FILE_BYTES = 32 << 20
MAX_VERTICES = 65_536
MAX_INDICES = 262_144
MAX_PRIMITIVES = 256
MAX_NODES = 4_096
MAX_IMAGE_BYTES = 16 << 20
MAX_TOTAL_IMAGE_BYTES = 32 << 20
MAX_IMAGE_DIM = 4096

# Mirror crates/etgold-modkit/src/prop_collision.rs
MAX_COL_PIECES = 512
MAX_HULL_VERTS = 64
MAX_HULL_FACES = 40
MIN_PIECE_EXTENT = 0.5
MAX_PIECE_EXTENT = 16_384.0
VALID_COL_KEYWORDS = {
    "wood",
    "metal",
    "glass",
    "grass",
    "gravel",
    "snow",
    "roof",
    "rubble",
    "ladder",
    "slick",
}
STOCK_VFS_PREFIXES = ("textures/", "models/")
# Keyword after `col_` marking a movement-only (CONTENTS_PLAYERCLIP) piece: `col_clip_*`.
CLIP_KEYWORD = "clip"
# Air fraction of a solid hull (rays through it that miss every drawable triangle).
SEE_THROUGH_WARN = 0.25
SEE_THROUGH_ERROR = 0.35
SEE_THROUGH_RAYS = 400
# glTF sampler wrap constants.
GLTF_WRAP_CLAMP_TO_EDGE = 33071
GLTF_WRAP_REPEAT = 10497


def check_inverted_winding(
    node_name: str,
    tris: list[tuple[tuple[float, float, float], tuple[float, float, float], tuple[float, float, float]]],
) -> list[str]:
    """Detect inside-out single-sided shells (negative signed volume on closed components, or
    strongly inward-facing normals on open tubes like tree trunks)."""
    if len(tris) < 4:
        return []
    # Quantize vertex positions to weld shared edges.
    def qv(p: tuple[float, float, float]) -> tuple[int, int, int]:
        return (round(p[0] * 32.0), round(p[1] * 32.0), round(p[2] * 32.0))

    edge_tris: dict[tuple[tuple[int, int, int], tuple[int, int, int]], list[int]] = {}
    qtris: list[tuple[tuple[int, int, int], tuple[int, int, int], tuple[int, int, int]]] = []
    for ti, (a, b, c) in enumerate(tris):
        qa, qb, qc = qv(a), qv(b), qv(c)
        qtris.append((qa, qb, qc))
        for u, v in ((qa, qb), (qb, qc), (qc, qa)):
            key = (u, v) if u <= v else (v, u)
            edge_tris.setdefault(key, []).append(ti)

    # Split into edge-connected components.
    visited = [False] * len(tris)
    errs: list[str] = []
    for start in range(len(tris)):
        if visited[start]:
            continue
        comp: list[int] = []
        q = [start]
        visited[start] = True
        while q:
            cur = q.pop()
            comp.append(cur)
            qa, qb, qc = qtris[cur]
            for u, v in ((qa, qb), (qb, qc), (qc, qa)):
                key = (u, v) if u <= v else (v, u)
                for nxt in edge_tris.get(key, ()):
                    if not visited[nxt]:
                        visited[nxt] = True
                        q.append(nxt)
        if len(comp) < 4:
            continue

        # Check whether component is closed (every edge shared by 2 triangles).
        comp_edges: dict[tuple[tuple[int, int, int], tuple[int, int, int]], int] = {}
        for ti in comp:
            qa, qb, qc = qtris[ti]
            for u, v in ((qa, qb), (qb, qc), (qc, qa)):
                key = (u, v) if u <= v else (v, u)
                comp_edges[key] = comp_edges.get(key, 0) + 1
        boundary_edges = sum(1 for cnt in comp_edges.values() if cnt == 1)

        if boundary_edges == 0:
            # Closed manifold shell: signed volume must be positive for outward normals!
            vol6 = 0.0
            for ti in comp:
                a, b, c = tris[ti]
                cx = b[1] * c[2] - b[2] * c[1]
                cy = b[2] * c[0] - b[0] * c[2]
                cz = b[0] * c[1] - b[1] * c[0]
                vol6 += a[0] * cx + a[1] * cy + a[2] * cz
            if vol6 < -6.0:
                errs.append(
                    f"INVERTED NORMALS: closed single-sided shell in '{node_name}' has negative "
                    f"signed volume ({vol6 / 6.0:.1f} u^3, {len(comp)} tris) — players will see "
                    "the inside! Run bmesh.ops.recalc_face_normals and verify with backface culling."
                )
        elif len(comp) >= 12:
            # Open single-sided tube/shell (e.g. open-bottom curved tree trunk): compare face
            # normals radially against local Z-slice centroids so tall curved trunks get ~-1.0
            # when inverted instead of being diluted by the global Z centroid.
            xs = [p[0] for ti in comp for p in tris[ti]]
            ys = [p[1] for ti in comp for p in tris[ti]]
            zs = [p[2] for ti in comp for p in tris[ti]]
            z_min_c, z_max_c = min(zs), max(zs)
            span_xy = max(max(xs) - min(xs), max(ys) - min(ys))
            span_z = z_max_c - z_min_c
            if span_xy > 4.0 and span_z > 8.0:
                n_bins = max(1, min(16, int(span_z // 24.0)))
                bin_sum_x = [0.0] * n_bins
                bin_sum_y = [0.0] * n_bins
                bin_cnt = [0] * n_bins
                for ti in comp:
                    for p in tris[ti]:
                        b = min(n_bins - 1, max(0, int((p[2] - z_min_c) / max(span_z, 1e-4) * n_bins)))
                        bin_sum_x[b] += p[0]
                        bin_sum_y[b] += p[1]
                        bin_cnt[b] += 1
                cx_all = sum(xs) / len(xs)
                cy_all = sum(ys) / len(ys)
                weighted_dot = 0.0
                total_area = 0.0
                for ti in comp:
                    a, b, c = tris[ti]
                    ux, uy, uz = b[0] - a[0], b[1] - a[1], b[2] - a[2]
                    vx, vy, vz = c[0] - a[0], c[1] - a[1], c[2] - a[2]
                    nx = uy * vz - uz * vy
                    ny = uz * vx - ux * vz
                    nz = ux * vy - uy * vx
                    n_xy = math.hypot(nx, ny)
                    if n_xy < 1e-4:
                        continue
                    tx = (a[0] + b[0] + c[0]) / 3.0
                    ty = (a[1] + b[1] + c[1]) / 3.0
                    tz = (a[2] + b[2] + c[2]) / 3.0
                    bi = min(n_bins - 1, max(0, int((tz - z_min_c) / max(span_z, 1e-4) * n_bins)))
                    bx = bin_sum_x[bi] / bin_cnt[bi] if bin_cnt[bi] else cx_all
                    by = bin_sum_y[bi] / bin_cnt[bi] if bin_cnt[bi] else cy_all
                    rx, ry = tx - bx, ty - by
                    r_xy = math.hypot(rx, ry)
                    if r_xy < 1e-3:
                        continue
                    dot = (nx * rx + ny * ry) / (n_xy * r_xy)
                    weighted_dot += dot * n_xy
                    total_area += n_xy
                if total_area > 1e-3 and (weighted_dot / total_area) < -0.25:
                    errs.append(
                        f"INVERTED NORMALS: open single-sided shell in '{node_name}' faces inward "
                        f"(avg radial outward dot = {weighted_dot / total_area:.2f}, {len(comp)} tris) — "
                        "check tube/lathe winding order and re-verify with backface culling enabled."
                    )
    return errs


def check_coplanar_zfighting(
    prim_tris: list[tuple[str, int, list[tuple[tuple[float, float, float], tuple[float, float, float], tuple[float, float, float]]]]],
) -> list[str]:
    """Detect overlapping coplanar faces from different materials/primitives (classic windowsill
    and wall-trim Z-fighting flicker)."""
    buckets: dict[tuple[int, int, int, int], list[tuple[str, int, tuple[float, float, float], tuple[float, float, float], tuple[float, float, float]]]] = {}
    for nname, mat_idx, tris in prim_tris:
        for a, b, c in tris:
            ux, uy, uz = b[0] - a[0], b[1] - a[1], b[2] - a[2]
            vx, vy, vz = c[0] - a[0], c[1] - a[1], c[2] - a[2]
            nx = uy * vz - uz * vy
            ny = uz * vx - ux * vz
            nz = ux * vy - uy * vx
            nlen = math.sqrt(nx * nx + ny * ny + nz * nz)
            if nlen < 4.0:
                continue
            nx, ny, nz = nx / nlen, ny / nlen, nz / nlen
            d = nx * a[0] + ny * a[1] + nz * a[2]
            # Canonicalize sign so same-facing coplanar faces share bucket.
            key = (round(nx * 20), round(ny * 20), round(nz * 20), round(d * 2))
            buckets.setdefault(key, []).append((nname, mat_idx, a, b, c))

    conflicts = 0
    examples: list[str] = []
    for entries in buckets.values():
        if len(entries) < 2 or len(entries) > 400:
            continue
        # Only flag cross-material / cross-primitive coplanar overlap.
        mats_present = {e[1] for e in entries}
        if len(mats_present) < 2:
            continue
        # Project onto dominant 2D axes.
        _, _, a0, b0, c0 = entries[0]
        ux, uy, uz = b0[0] - a0[0], b0[1] - a0[1], b0[2] - a0[2]
        vx, vy, vz = c0[0] - a0[0], c0[1] - a0[1], c0[2] - a0[2]
        an = (abs(uy * vz - uz * vy), abs(uz * vx - ux * vz), abs(ux * vy - uy * vx))
        drop_axis = an.index(max(an))
        axes = [i for i in range(3) if i != drop_axis]

        def bbox2d(a, b, c):
            xs = (a[axes[0]], b[axes[0]], c[axes[0]])
            ys = (a[axes[1]], b[axes[1]], c[axes[1]])
            return (min(xs), max(xs), min(ys), max(ys))

        boxes = [bbox2d(e[2], e[3], e[4]) for e in entries]
        for i in range(len(entries)):
            ni, mi, ai, bi, ci = entries[i]
            x0i, x1i, y0i, y1i = boxes[i]
            for j in range(i + 1, len(entries)):
                nj, mj, aj, bj, cj = entries[j]
                if mi == mj:
                    continue
                x0j, x1j, y0j, y1j = boxes[j]
                ox = min(x1i, x1j) - max(x0i, x0j)
                oy = min(y1i, y1j) - max(y0i, y0j)
                if ox > 1.5 and oy > 1.5:
                    # Check true plane distance < 0.25u
                    ux, uy, uz = bi[0] - ai[0], bi[1] - ai[1], bi[2] - ai[2]
                    vx, vy, vz = ci[0] - ai[0], ci[1] - ai[1], ci[2] - ai[2]
                    nx, ny, nz = uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx
                    nlen = math.sqrt(nx * nx + ny * ny + nz * nz)
                    if nlen < 1e-6:
                        continue
                    dist = abs(((aj[0] - ai[0]) * nx + (aj[1] - ai[1]) * ny + (aj[2] - ai[2]) * nz) / nlen)
                    if dist < 0.25:
                        conflicts += 1
                        if len(examples) < 3:
                            examples.append(f"{ni}(mat {mi}) vs {nj}(mat {mj}) overlap ~{ox:.1f}x{oy:.1f}u")
                        break
            if conflicts >= 12:
                break
    if conflicts:
        return [
            f"Z-FIGHTING: detected {conflicts}+ coplanar overlapping face pair(s) across different "
            f"materials ({'; '.join(examples)}). Offset trims/sills/frames >= 1.5u proud of walls "
            "or recess openings cleanly so faces never share the same plane."
        ]
    return []


def check_alpha_card_edges(gltf: dict[str, Any], bin_chunk: bytes) -> list[str]:
    """Flag alpha-masked textures whose opaque pixels touch the 1px border while using REPEAT
    wrap mode (causes visible lines sticking out of leaves in-engine)."""
    try:
        from PIL import Image
    except ImportError:
        return []
    materials = gltf.get("materials", [])
    textures = gltf.get("textures", [])
    samplers = gltf.get("samplers", [])
    images = gltf.get("images", [])
    warns: list[str] = []
    checked_imgs: set[int] = set()
    for mat in materials:
        if mat.get("alphaMode") != "MASK":
            continue
        bct = (mat.get("pbrMetallicRoughness") or {}).get("baseColorTexture")
        if not bct:
            continue
        tex_idx = bct.get("index")
        if tex_idx is None or tex_idx >= len(textures):
            continue
        tex = textures[tex_idx]
        samp_idx = tex.get("sampler")
        wrap_s = GLTF_WRAP_REPEAT
        wrap_t = GLTF_WRAP_REPEAT
        if samp_idx is not None and samp_idx < len(samplers):
            wrap_s = samplers[samp_idx].get("wrapS", GLTF_WRAP_REPEAT)
            wrap_t = samplers[samp_idx].get("wrapT", GLTF_WRAP_REPEAT)
        if wrap_s == GLTF_WRAP_CLAMP_TO_EDGE and wrap_t == GLTF_WRAP_CLAMP_TO_EDGE:
            continue
        src_idx = tex.get("source")
        if src_idx is None or src_idx >= len(images) or src_idx in checked_imgs:
            continue
        checked_imgs.add(src_idx)
        bv_idx = images[src_idx].get("bufferView")
        if bv_idx is None:
            continue
        bv = gltf["bufferViews"][bv_idx]
        off = bv.get("byteOffset", 0)
        raw = bin_chunk[off : off + bv["byteLength"]]
        try:
            im = Image.open(io.BytesIO(raw)).convert("RGBA")
        except Exception:
            continue
        w, h = im.size
        px = im.load()
        top_hit = any(px[x, 0][3] > 32 for x in range(w))
        bot_hit = any(px[x, h - 1][3] > 32 for x in range(w))
        left_hit = any(px[0, y][3] > 32 for y in range(h))
        right_hit = any(px[w - 1, y][3] > 32 for y in range(h))
        if (wrap_t != GLTF_WRAP_CLAMP_TO_EDGE and (top_hit or bot_hit)) or (
            wrap_s != GLTF_WRAP_CLAMP_TO_EDGE and (left_hit or right_hit)
        ):
            mname = mat.get("name", f"image_{src_idx}")
            warns.append(
                f"ALPHA CARD EDGE BLEED: material '{mname}' uses REPEAT wrap with opaque pixels on "
                "the texture border — this creates visible thin lines sticking out of leaves! Set "
                "tex.extension='EXTEND' (CLAMP_TO_EDGE) and leave a >=2px transparent border margin."
            )
    return warns


def split_col_name(nname: str) -> tuple[str, bool]:
    """Return (`col_` suffix without the clip keyword, is_clip)."""
    rest = nname[4:]
    head = rest[: len(CLIP_KEYWORD)]
    tail = rest[len(CLIP_KEYWORD) : len(CLIP_KEYWORD) + 1]
    if head.lower() == CLIP_KEYWORD and not tail.isalpha():
        return rest[len(CLIP_KEYWORD) :].lstrip("_"), True
    return rest, False


def hull_air_fraction(hull_pts: list, tris: Any, np: Any, rays: int = SEE_THROUGH_RAYS) -> float | None:
    """Fraction of random rays through the convex hull of `hull_pts` that hit no triangle in
    `tris` (N x 3 x 3, id Tech 3 units) within the hull (+-1u). `None` when not measurable."""
    from itertools import combinations

    pts = np.unique(np.round(np.asarray(hull_pts, dtype=np.float64) * 64.0) / 64.0, axis=0)
    if len(pts) < 4:
        return None
    lo, hi = pts.min(0), pts.max(0)
    if len(pts) > 64:
        pts = np.array([[x, y, z] for x in (lo[0], hi[0]) for y in (lo[1], hi[1]) for z in (lo[2], hi[2])])
    idx = np.array(list(combinations(range(len(pts)), 3)))
    a, b, c = pts[idx[:, 0]], pts[idx[:, 1]], pts[idx[:, 2]]
    nrm = np.cross(b - a, c - a)
    ln = np.linalg.norm(nrm, axis=1)
    keep = ln > 1e-6
    nrm = nrm[keep] / ln[keep, None]
    d = (nrm * a[keep]).sum(1)
    side = nrm @ pts.T - d[:, None]
    eps = max(float((hi - lo).max()) * 1e-4, 0.01)
    out_pos = (side <= eps).all(1)
    out_neg = (side >= -eps).all(1)
    planes = np.concatenate([np.c_[nrm[out_pos], d[out_pos]], np.c_[-nrm[out_neg], -d[out_neg]]])
    # Merge duplicate planes (several triangles per face).
    uniq: list = []
    for pl in planes:
        if not any(np.dot(pl[:3], q[:3]) >= 0.99999 and abs(pl[3] - q[3]) <= eps * 4 for q in uniq):
            uniq.append(pl)
    planes = np.array(uniq)
    if len(planes) > MAX_HULL_FACES:
        # etgold-modkit falls back to the AABB box: measure what will actually be compiled.
        planes = np.array(
            [[1, 0, 0, hi[0]], [-1, 0, 0, -lo[0]], [0, 1, 0, hi[1]], [0, -1, 0, -lo[1]], [0, 0, 1, hi[2]], [0, 0, -1, -lo[2]]],
            dtype=np.float64,
        )
    if len(planes) < 4:
        return None
    center, ext = (lo + hi) / 2, hi - lo
    near = tris[((tris.max(1) >= lo - 1.0) & (tris.min(1) <= hi + 1.0)).all(1)]
    v0 = near[:, 0]
    e1, e2 = near[:, 1] - v0, near[:, 2] - v0
    rng = np.random.default_rng(0x5EE)
    tested = air = 0
    for _ in range(rays):
        dvec = rng.normal(size=3)
        dvec /= np.linalg.norm(dvec)
        org = center + (rng.random(3) - 0.5) * ext * 0.9
        nd = planes[:, :3] @ dvec
        no = planes[:, :3] @ org - planes[:, 3]
        if ((np.abs(nd) < 1e-12) & (no > 0)).any():
            continue
        with np.errstate(divide="ignore", invalid="ignore"):
            t = -no / nd
        t0 = t[nd < 0].max(initial=-1e18)
        t1 = t[nd > 0].min(initial=1e18)
        if t1 - t0 < 1.0:
            continue
        tested += 1
        if len(near) == 0:
            air += 1
            continue
        p = np.cross(dvec, e2)
        det = (e1 * p).sum(1)
        ok = np.abs(det) > 1e-9
        inv = np.where(ok, 1.0 / np.where(ok, det, 1.0), 0.0)
        s = org - v0
        u = (s * p).sum(1) * inv
        q = np.cross(s, e1)
        v = (q * dvec).sum(1) * inv
        tt = (e2 * q).sum(1) * inv
        if not (ok & (u >= 0) & (v >= 0) & (u + v <= 1) & (tt >= t0 - 1.0) & (tt <= t1 + 1.0)).any():
            air += 1
    return air / tested if tested >= 20 else None


def parse_glb(path: Path) -> tuple[dict[str, Any], bytes, int]:
    raw = path.read_bytes()
    size = len(raw)
    if size < 20:
        raise ValueError("file smaller than GLB header")
    magic, version, length = struct.unpack_from("<4sII", raw, 0)
    if magic != b"glTF":
        raise ValueError(f"bad GLB magic {magic!r}")
    if version != 2:
        raise ValueError(f"unsupported glTF version {version}")
    if length > size:
        raise ValueError(f"truncated GLB: header length {length} > file size {size}")

    offset = 12
    gltf_json: dict[str, Any] | None = None
    bin_chunk: bytes | None = None
    while offset + 8 <= length:
        chunk_len, chunk_type = struct.unpack_from("<I4s", raw, offset)
        offset += 8
        if offset + chunk_len > length:
            raise ValueError("chunk extends past GLB length")
        payload = raw[offset : offset + chunk_len]
        offset += chunk_len
        if chunk_type == b"JSON" and gltf_json is None:
            gltf_json = json.loads(payload.decode("utf-8"))
        elif chunk_type == b"BIN\x00" and bin_chunk is None:
            bin_chunk = payload

    if gltf_json is None:
        raise ValueError("missing JSON chunk")
    if bin_chunk is None:
        raise ValueError("missing BIN chunk (self-contained .glb required)")
    return gltf_json, bin_chunk, size


def image_dims(img_bytes: bytes, mime: str) -> tuple[int, int] | None:
    if img_bytes.startswith(b"\x89PNG\r\n\x1a\n") and len(img_bytes) >= 24:
        w, h = struct.unpack_from(">II", img_bytes, 16)
        return w, h
    try:
        from PIL import Image

        with Image.open(io.BytesIO(img_bytes)) as im:
            return im.size
    except Exception:
        return None


def is_pot(n: int) -> bool:
    return n > 0 and (n & (n - 1)) == 0


def read_vec3_accessor(gltf: dict[str, Any], bin_chunk: bytes, acc_idx: int) -> list[tuple[float, float, float]]:
    acc = gltf["accessors"][acc_idx]
    if "sparse" in acc:
        raise ValueError(f"accessor {acc_idx} uses unsupported sparse encoding")
    if acc.get("type") != "VEC3" or acc.get("componentType") != 5126:
        raise ValueError(f"accessor {acc_idx} is not float32 VEC3")
    bv = gltf["bufferViews"][acc["bufferView"]]
    base = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
    stride = bv.get("byteStride") or 12
    count = acc["count"]
    out: list[tuple[float, float, float]] = []
    for i in range(count):
        x, y, z = struct.unpack_from("<fff", bin_chunk, base + i * stride)
        out.append((x, y, z))
    return out


def read_indices(gltf: dict[str, Any], bin_chunk: bytes, acc_idx: int) -> list[int]:
    acc = gltf["accessors"][acc_idx]
    bv = gltf["bufferViews"][acc["bufferView"]]
    fmt = {5121: "B", 5123: "H", 5125: "I"}.get(acc["componentType"])
    if fmt is None or acc.get("type") != "SCALAR":
        raise ValueError(f"index accessor {acc_idx} has unsupported layout")
    off = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
    return list(struct.unpack_from(f"<{acc['count']}{fmt}", bin_chunk, off))


def read_color0_red(gltf: dict[str, Any], bin_chunk: bytes, acc_idx: int) -> list[float]:
    acc = gltf["accessors"][acc_idx]
    if "sparse" in acc:
        raise ValueError(f"accessor {acc_idx} uses unsupported sparse encoding")
    acc_type = acc.get("type")
    comp = acc.get("componentType")
    if acc_type not in ("VEC3", "VEC4"):
        raise ValueError(f"COLOR_0 accessor {acc_idx} has unsupported type {acc_type}")
    comp_count = 3 if acc_type == "VEC3" else 4
    bv = gltf["bufferViews"][acc["bufferView"]]
    base = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
    count = acc["count"]
    out: list[float] = []
    if comp == 5126:  # FLOAT
        stride = bv.get("byteStride") or (comp_count * 4)
        for i in range(count):
            out.append(struct.unpack_from("<f", bin_chunk, base + i * stride)[0])
    elif comp == 5123:  # UNSIGNED_SHORT normalized
        stride = bv.get("byteStride") or (comp_count * 2)
        for i in range(count):
            out.append(struct.unpack_from("<H", bin_chunk, base + i * stride)[0] / 65535.0)
    elif comp == 5121:  # UNSIGNED_BYTE normalized
        stride = bv.get("byteStride") or comp_count
        for i in range(count):
            out.append(bin_chunk[base + i * stride] / 255.0)
    else:
        raise ValueError(f"COLOR_0 accessor {acc_idx} has unsupported componentType {comp}")
    return out


def mat4_mul(a: list[float], b: list[float]) -> list[float]:
    # Column-major 4x4 multiplication
    out = [0.0] * 16
    for col in range(4):
        for row in range(4):
            out[col * 4 + row] = sum(a[k * 4 + row] * b[col * 4 + k] for k in range(4))
    return out


def mat4_identity() -> list[float]:
    return [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]


def node_local_matrix(node: dict[str, Any]) -> list[float]:
    if "matrix" in node:
        return [float(x) for x in node["matrix"]]
    tx, ty, tz = node.get("translation", [0.0, 0.0, 0.0])
    qx, qy, qz, qw = node.get("rotation", [0.0, 0.0, 0.0, 1.0])
    sx, sy, sz = node.get("scale", [1.0, 1.0, 1.0])

    xx, yy, zz = qx * qx, qy * qy, qz * qz
    xy, xz, yz = qx * qy, qx * qz, qy * qz
    wx, wy, wz = qw * qx, qw * qy, qw * qz

    return [
        (1 - 2 * (yy + zz)) * sx,
        (2 * (xy + wz)) * sx,
        (2 * (xz - wy)) * sx,
        0.0,
        (2 * (xy - wz)) * sy,
        (1 - 2 * (xx + zz)) * sy,
        (2 * (yz + wx)) * sy,
        0.0,
        (2 * (xz + wy)) * sz,
        (2 * (yz - wx)) * sz,
        (1 - 2 * (xx + yy)) * sz,
        0.0,
        tx,
        ty,
        tz,
        1.0,
    ]


def transform_point(m: list[float], p: tuple[float, float, float]) -> tuple[float, float, float]:
    x, y, z = p
    return (
        m[0] * x + m[4] * y + m[8] * z + m[12],
        m[1] * x + m[5] * y + m[9] * z + m[13],
        m[2] * x + m[6] * y + m[10] * z + m[14],
    )


def gltf_to_id_tech(p: tuple[float, float, float]) -> tuple[float, float, float]:
    return (p[0], -p[2], p[1])


def validate_glb(
    path: Path,
    *,
    is_lod1: bool,
    expect_solid: bool,
    expect_wind_sway: bool,
    allowed_original_mats: set[str],
) -> tuple[list[str], list[str], dict[str, Any]]:
    errors: list[str] = []
    warnings: list[str] = []

    gltf, bin_chunk, file_bytes = parse_glb(path)

    if file_bytes > MAX_FILE_BYTES:
        errors.append(f"file size {file_bytes} exceeds GlbLimits::runtime_prop cap ({MAX_FILE_BYTES})")

    for ext_name in gltf.get("extensionsRequired", []):
        errors.append(f"unsupported required glTF extension: {ext_name}")
    for ext_name in gltf.get("extensionsUsed", []):
        if "draco" in ext_name.lower() or "meshopt" in ext_name.lower():
            errors.append(f"unsupported compression extension: {ext_name}")

    if gltf.get("animations"):
        errors.append("static props must not contain glTF animations")
    if gltf.get("skins"):
        errors.append("static props must not contain glTF skins")

    for buf in gltf.get("buffers", []):
        if "uri" in buf:
            errors.append("external buffer URI is unsupported; must be self-contained .glb")

    # Images check
    images = gltf.get("images", [])
    total_img_bytes = 0
    for idx, img in enumerate(images):
        if "uri" in img:
            errors.append(f"image[{idx}] uses external URI ({img['uri']}); must be embedded or VFS-referenced")
            continue
        bv_idx = img.get("bufferView")
        if bv_idx is None:
            errors.append(f"image[{idx}] has neither uri nor bufferView")
            continue
        bv = gltf["bufferViews"][bv_idx]
        off = bv.get("byteOffset", 0)
        ln = bv["byteLength"]
        total_img_bytes += ln
        if ln > MAX_IMAGE_BYTES:
            errors.append(f"image[{idx}] size {ln} exceeds cap ({MAX_IMAGE_BYTES})")
        img_bytes = bin_chunk[off : off + ln]
        dims = image_dims(img_bytes, img.get("mimeType", ""))
        if dims:
            w, h = dims
            if w > MAX_IMAGE_DIM or h > MAX_IMAGE_DIM:
                errors.append(f"image[{idx}] dimensions {w}x{h} exceed {MAX_IMAGE_DIM}")
            if not (is_pot(w) and is_pot(h)):
                warnings.append(f"image[{idx}] dimensions {w}x{h} are not power-of-two")
    if total_img_bytes > MAX_TOTAL_IMAGE_BYTES:
        errors.append(f"total embedded images {total_img_bytes} exceed cap ({MAX_TOTAL_IMAGE_BYTES})")

    # Material & copyright check
    materials = gltf.get("materials", [])
    mat_summary: list[dict[str, Any]] = []
    for idx, mat in enumerate(materials):
        mname = (mat.get("name") or f"material_{idx}").strip()
        pbr = mat.get("pbrMetallicRoughness", {})
        has_tex = any(
            k in pbr for k in ("baseColorTexture", "metallicRoughnessTexture")
        ) or any(k in mat for k in ("normalTexture", "occlusionTexture", "emissiveTexture"))
        extras = mat.get("extras") or {}
        is_vfs_ref = (
            mname.lower().startswith(STOCK_VFS_PREFIXES)
            or bool(extras.get("etgold_vfs_texture"))
            or extras.get("etgold_material_source") == "vfs"
        )
        if is_vfs_ref and has_tex and mname.lower() not in allowed_original_mats:
            errors.append(
                f"COPYRIGHT GUARD: VFS-referenced material '{mname}' embeds image texture(s) in {path.name}! "
                "Strip preview textures before export so copyrighted pak0/HD pixels are never committed."
            )
        mat_summary.append(
            {
                "name": mname,
                "mode": "vfs-ref" if is_vfs_ref else ("embedded-pbr" if has_tex else "factor-only"),
                "has_embedded_texture": has_tex,
            }
        )

    # Walk scene graph iteratively
    scenes = gltf.get("scenes", [])
    if not scenes:
        errors.append("glTF has no scenes")
        return errors, warnings, {}
    scene = scenes[gltf.get("scene", 0)]
    nodes = gltf.get("nodes", [])
    meshes = gltf.get("meshes", [])

    stack: list[tuple[int, list[float]]] = [(n, mat4_identity()) for n in scene.get("nodes", [])]
    visited = 0
    total_verts = 0
    total_indices = 0
    total_prims = 0
    render_prims = 0
    col_nodes: list[dict[str, Any]] = []
    col_points: list[tuple[str, bool, list]] = []
    render_tris: list = []
    single_sided_prims: list[tuple[str, list]] = []
    zfight_prims: list[tuple[str, int, list]] = []
    sway_prims = 0
    sway_min = float("inf")
    sway_max = float("-inf")

    lo = [float("inf")] * 3
    hi = [float("-inf")] * 3

    while stack:
        node_idx, parent_m = stack.pop()
        visited += 1
        if visited > MAX_NODES:
            errors.append(f"node visits exceed cap ({MAX_NODES})")
            break
        node = nodes[node_idx]
        world_m = mat4_mul(parent_m, node_local_matrix(node))
        nname = node.get("name", "")
        is_col = nname.lower().startswith("col_")

        if "mesh" in node:
            mesh = meshes[node["mesh"]]
            for prim in mesh.get("primitives", []):
                if prim.get("mode", 4) != 4:
                    warnings.append(f"node '{nname}' has non-triangle primitive mode {prim.get('mode')}")
                    continue
                total_prims += 1
                pos_idx = prim.get("attributes", {}).get("POSITION")
                if pos_idx is None:
                    errors.append(f"node '{nname}' primitive missing POSITION")
                    continue
                positions = read_vec3_accessor(gltf, bin_chunk, pos_idx)
                vcount = len(positions)
                total_verts += vcount

                if "indices" in prim:
                    icount = gltf["accessors"][prim["indices"]]["count"]
                else:
                    icount = vcount
                total_indices += icount

                et_pts = [gltf_to_id_tech(transform_point(world_m, p)) for p in positions]
                if any(not all(math.isfinite(c) for c in p) for p in et_pts):
                    errors.append(f"node '{nname}' contains non-finite vertex positions")
                    continue

                if is_col:
                    if is_lod1:
                        errors.append(f"LOD1 must not contain collision node '{nname}'")
                    rest, is_clip = split_col_name(nname)
                    col_points.append((nname, is_clip, et_pts))
                    kw = ""
                    for ch in rest:
                        if ch.isalpha():
                            kw += ch.lower()
                        else:
                            break
                    if kw and kw not in VALID_COL_KEYWORDS:
                        # Generic col_<partname> is allowed by prop_collision.rs (defaults to flags=0),
                        # so inform only if it looks like a typo or unknown surface tag.
                        pass
                    unique = {(round(p[0] * 64), round(p[1] * 64), round(p[2] * 64)) for p in et_pts}
                    clo = [min(p[i] for p in et_pts) for i in range(3)]
                    chi = [max(p[i] for p in et_pts) for i in range(3)]
                    cext = [chi[i] - clo[i] for i in range(3)]
                    if min(cext) < MIN_PIECE_EXTENT:
                        errors.append(f"collision node '{nname}' has degenerate thin extent {cext}")
                    if max(cext) > MAX_PIECE_EXTENT:
                        errors.append(f"collision node '{nname}' exceeds max extent {MAX_PIECE_EXTENT}")
                    if len(unique) < 4:
                        errors.append(f"collision node '{nname}' has < 4 unique vertices")
                    elif len(unique) > MAX_HULL_VERTS:
                        warnings.append(
                            f"collision node '{nname}' has {len(unique)} unique verts (> {MAX_HULL_VERTS}); "
                            "etgold-modkit will fall back to its AABB box"
                        )
                    col_nodes.append({"name": nname, "unique_verts": len(unique), "extent": [round(x, 2) for x in cext]})
                else:
                    render_prims += 1
                    tri_idx = (
                        read_indices(gltf, bin_chunk, prim["indices"])
                        if "indices" in prim
                        else list(range(vcount))
                    )
                    prim_tri_list = [
                        (et_pts[tri_idx[k]], et_pts[tri_idx[k + 1]], et_pts[tri_idx[k + 2]])
                        for k in range(0, len(tri_idx) - 2, 3)
                        if max(tri_idx[k : k + 3]) < vcount
                    ]
                    render_tris.extend(prim_tri_list)
                    mat_idx = prim.get("material", -1)
                    mat_obj = materials[mat_idx] if 0 <= mat_idx < len(materials) else {}
                    if not mat_obj.get("doubleSided", False):
                        single_sided_prims.append((nname, prim_tri_list))
                    if mat_obj.get("alphaMode", "OPAQUE") == "OPAQUE":
                        zfight_prims.append((nname, mat_idx, prim_tri_list))
                    attrs = prim.get("attributes", {})
                    if "TEXCOORD_0" not in attrs:
                        warnings.append(f"render node '{nname}' missing TEXCOORD_0 UVs")
                    if nname.startswith("etg_baked_"):
                        # Static light tint, including LOD1. Match glb_override.rs.
                        color = attrs.get("COLOR_0")
                        if color is None:
                            errors.append(f"baked render node '{nname}' missing COLOR_0")
                        else:
                            acc = gltf["accessors"][color]
                            if (acc.get("count") != vcount or acc.get("type") != "VEC4"
                                    or acc.get("componentType") != 5121 or not acc.get("normalized")):
                                errors.append(f"'{nname}' expects one normalized RGBA8 tint per vertex")
                            else:
                                read_color0_red(gltf, bin_chunk, color)
                    elif "COLOR_0" in attrs:
                        sway_prims += 1
                        reds = read_color0_red(gltf, bin_chunk, attrs["COLOR_0"])
                        if any(not math.isfinite(r) or r < -1e-3 or r > 1.001 for r in reds):
                            errors.append(f"render node '{nname}' COLOR_0.r sway weights out of [0, 1]")
                        elif reds:
                            sway_min = min(sway_min, min(reds))
                            sway_max = max(sway_max, max(reds))
                    for p in et_pts:
                        for i in range(3):
                            lo[i] = min(lo[i], p[i])
                            hi[i] = max(hi[i], p[i])

        for child in node.get("children", []):
            stack.append((child, world_m))

    if total_verts > MAX_VERTICES:
        errors.append(f"total vertices {total_verts} exceed cap ({MAX_VERTICES})")
    if total_indices > MAX_INDICES:
        errors.append(f"total indices {total_indices} exceed cap ({MAX_INDICES})")
    if total_prims > MAX_PRIMITIVES:
        errors.append(f"total primitives {total_prims} exceed cap ({MAX_PRIMITIVES})")
    if len(col_nodes) > MAX_COL_PIECES:
        errors.append(f"collision pieces {len(col_nodes)} exceed cap ({MAX_COL_PIECES})")
    if render_prims == 0:
        errors.append("no drawable non-collision triangle primitives found")
    if not is_lod1:
        for sname, stris in single_sided_prims:
            errors.extend(check_inverted_winding(sname, stris))
        warnings.extend(check_coplanar_zfighting(zfight_prims))
        warnings.extend(check_alpha_card_edges(gltf, bin_chunk))
    see_through: list[dict[str, Any]] = []
    if not is_lod1 and col_points and render_tris:
        try:
            import numpy as np
        except ImportError:
            warnings.append("numpy not installed; see-through collision hull check skipped")
        else:
            tris = np.asarray(render_tris, dtype=np.float64)
            for cname, is_clip, pts in col_points:
                if is_clip:
                    continue
                air = hull_air_fraction(pts, tris, np)
                if air is None or air <= SEE_THROUGH_WARN:
                    continue
                see_through.append({"name": cname, "air": round(air, 2)})
                msg = (
                    f"solid collision node '{cname}' is {air:.0%} air (rays through it miss the "
                    "visible mesh): bullets, marks and line of sight stop on nothing. Hug the "
                    "visible parts with thin solid pieces and move the coarse movement volume to "
                    "`col_clip_*`"
                )
                if air > SEE_THROUGH_ERROR:
                    errors.append(msg)
                else:
                    warnings.append(msg)
    if not is_lod1 and expect_solid and not col_nodes:
        errors.append("solid prop LOD0 is missing `col_*` collision nodes (set solid = false in prop.toml if non-solid)")
    if not is_lod1 and expect_wind_sway:
        if sway_prims == 0 or sway_max <= 1e-4:
            warnings.append(
                "prop.toml sets wind_sway = true, but LOD0 has no movable COLOR_0 sway weights (> 0); "
                "bake weights with prop_lib.apply_foliage_sway_weights / apply_canopy_sway_weights"
            )
    if is_lod1 and sway_prims > 0:
        warnings.append(
            f"LOD1 contains COLOR_0 sway weights on {sway_prims} primitive(s); keep LOD1 static (no sway weights)"
        )

    bounds = None
    if all(math.isfinite(x) for x in lo + hi):
        size = [round(hi[i] - lo[i], 2) for i in range(3)]
        bounds = {
            "mins_et_zup": [round(x, 2) for x in lo],
            "maxs_et_zup": [round(x, 2) for x in hi],
            "size_et_zup": size,
        }
        if abs(lo[2]) > 32.0:
            warnings.append(
                f"drawable min_z is {lo[2]:.1f}u (expected near 0.0 for ground-origin props; "
                "sunk building plinths like -16u are OK)"
            )

    summary = {
        "file": str(path),
        "file_bytes": file_bytes,
        "vertices": total_verts,
        "triangles": total_indices // 3,
        "render_primitives": render_prims,
        "collision_pieces": len(col_nodes),
        "clip_pieces": sum(1 for _, is_clip, _ in col_points if is_clip),
        "see_through_hulls": see_through,
        "embedded_images": len(images),
        "sway_primitives": sway_prims,
        "sway_weight_range": (
            [round(sway_min, 3), round(sway_max, 3)] if sway_prims > 0 and math.isfinite(sway_min) else None
        ),
        "bounds": bounds,
        "materials": mat_summary,
    }
    return errors, warnings, summary


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate an ETGold prop directory and its .glb outputs")
    parser.add_argument("prop_dir", help="Path to maps/<map>/props/<prop_name>")
    args = parser.parse_args()

    prop_dir = Path(args.prop_dir).resolve()
    if not prop_dir.is_dir():
        print(f"ERROR: Not a directory: {prop_dir}", file=sys.stderr)
        return 2

    prop_name = prop_dir.name
    expect_solid = True
    expect_wind_sway = False
    expect_enterable = False
    allowed_original_mats: set[str] = set()
    manifest_path = prop_dir / "prop.toml"
    all_errors: list[str] = []
    all_warnings: list[str] = []

    if manifest_path.is_file():
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        prop_tbl = manifest.get("prop", {})
        if prop_tbl.get("name"):
            prop_name = str(prop_tbl["name"])
        expect_solid = bool(prop_tbl.get("solid", True))
        expect_wind_sway = bool(prop_tbl.get("wind_sway", False))
        expect_enterable = bool(prop_tbl.get("enterable", False))
        for mat_cfg in manifest.get("material", []):
            if mat_cfg.get("source") == "original" and mat_cfg.get("name"):
                allowed_original_mats.add(str(mat_cfg["name"]).lower())
    else:
        all_warnings.append("prop.toml not found (recommended for map/texture metadata)")

    lod0 = prop_dir / f"{prop_name}.glb"
    lod1 = prop_dir / f"{prop_name}_lod1.glb"

    if not lod0.is_file():
        print(f"ERROR: Missing LOD0 model: {lod0}", file=sys.stderr)
        return 1

    report: dict[str, Any] = {}
    errs0, warns0, sum0 = validate_glb(
        lod0,
        is_lod1=False,
        expect_solid=expect_solid,
        expect_wind_sway=expect_wind_sway,
        allowed_original_mats=allowed_original_mats,
    )
    all_errors.extend(f"[LOD0] {e}" for e in errs0)
    all_warnings.extend(f"[LOD0] {w}" for w in warns0)
    if expect_enterable:
        b0 = sum0.get("bounds")
        if b0 and b0["mins_et_zup"][2] > -16.0:
            all_warnings.append(
                f"[LOD0] enterable building min_z is {b0['mins_et_zup'][2]:.1f}u; extend a solid "
                "foundation skirt down to z <= -24u and raise the interior floor slab >= +12u so "
                "buildings never float on slopes or let terrain clip through the ground floor"
            )
    report["lod0"] = sum0

    if lod1.is_file():
        errs1, warns1, sum1 = validate_glb(
            lod1,
            is_lod1=True,
            expect_solid=False,
            expect_wind_sway=False,
            allowed_original_mats=allowed_original_mats,
        )
        all_errors.extend(f"[LOD1] {e}" for e in errs1)
        all_warnings.extend(f"[LOD1] {w}" for w in warns1)
        report["lod1"] = sum1
        if sum1.get("triangles", 0) > sum0.get("triangles", 0):
            all_warnings.append(
                f"[LOD1] triangle count ({sum1['triangles']}) exceeds LOD0 ({sum0['triangles']})"
            )

    report["errors"] = all_errors
    report["warnings"] = all_warnings
    report["ok"] = len(all_errors) == 0
    print(json.dumps(report, indent=2))
    return 0 if not all_errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
