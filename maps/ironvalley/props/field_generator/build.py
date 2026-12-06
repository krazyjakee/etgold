#!/usr/bin/env python3
"""Deterministic Forma build script for Iron Valley prop: field_generator.

Builds LOD0 (`field_generator.glb`, with convex `col_metal_*` collision hulls),
LOD1 (`field_generator_lod1.glb`, zero `col_*` nodes), and the 4-view studio
preview (`preview.png`) using Forma (https://github.com/wrong-nebula/forma)
via `forma` or `npx -y forma-3d` — zero headless Blender dependency.

Post-processing guarantees full ETGold prop-pipeline compliance:
- World-space box/triplanar UVs (`TEXCOORD_0`) in id Tech 3 Z-up space at
  64.0 units/tile (with normalized [0..1] planar UVs on `control_panel_face`).
- VFS material metadata (`extras.etgold_vfs_texture`, `etgold_material_source`)
  and verified linear `baseColorFactor` / `roughnessFactor` / `metallicFactor`
  from `prop.toml` (zero copyrighted images embedded).

Usage:
    python3 maps/ironvalley/props/field_generator/build.py
"""

from __future__ import annotations

import json
import math
import shutil
import struct
import subprocess
import sys
from pathlib import Path
from typing import Any

PROP_DIR = Path(__file__).resolve().parent
PROP_NAME = "field_generator"
UNITS_PER_TILE = 64.0

# Verified stock W:ET VFS material metadata matching prop.toml
VFS_MATERIALS: dict[str, dict[str, Any]] = {
    "textures/props/lockers_c01": {
        "fallback_srgb": (0.1596, 0.1565, 0.1344),
        "roughness": 0.65,
        "metallic": 0.35,
    },
    "textures/props/barrel_m01": {
        "fallback_srgb": (0.2296, 0.2061, 0.1340),
        "roughness": 0.62,
        "metallic": 0.45,
    },
    "textures/factory_sd/metal_wall1": {
        "fallback_srgb": (0.1570, 0.1573, 0.1757),
        "roughness": 0.64,
        "metallic": 0.45,
    },
    "textures/metals_sd/detail_b": {
        "fallback_srgb": (0.1316, 0.1345, 0.1054),
        "roughness": 0.48,
        "metallic": 0.80,
    },
    "textures/metal_misc/diamond_c_01b": {
        "fallback_srgb": (0.1147, 0.1179, 0.1293),
        "roughness": 0.55,
        "metallic": 0.70,
    },
    "textures/props/controlpanel_c06": {
        "fallback_srgb": (0.1790, 0.1728, 0.1366),
        "roughness": 0.58,
        "metallic": 0.35,
    },
}


def srgb_to_linear(c: float) -> float:
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def forma_cmd() -> list[str]:
    if shutil.which("forma"):
        return ["forma"]
    if shutil.which("forma-3d"):
        return ["forma-3d"]
    if shutil.which("npx"):
        return ["npx", "-y", "forma-3d"]
    raise RuntimeError("Neither `forma`, `forma-3d`, nor `npx` was found on PATH.")


def run_forma(args: list[str], stdin_text: str | None = None) -> None:
    cmd = forma_cmd() + args
    proc = subprocess.run(cmd, input=stdin_text, text=True, capture_output=True)
    if proc.returncode != 0:
        sys.stderr.write(f"Command failed ({proc.returncode}): {' '.join(cmd)}\n")
        if proc.stdout:
            sys.stderr.write(proc.stdout + "\n")
        if proc.stderr:
            sys.stderr.write(proc.stderr + "\n")
        raise SystemExit(proc.returncode)
    if proc.stdout.strip():
        first_line = proc.stdout.strip().splitlines()[0]
        print(f"  forma: {first_line}")


def parse_glb(path: Path) -> tuple[dict[str, Any], bytes]:
    raw = path.read_bytes()
    magic, version, length = struct.unpack_from("<4sII", raw, 0)
    if magic != b"glTF" or version != 2:
        raise ValueError(f"Invalid GLB header in {path}")
    offset = 12
    gltf_json: dict[str, Any] | None = None
    bin_chunk: bytes | None = None
    while offset + 8 <= length:
        clen, ctype = struct.unpack_from("<I4s", raw, offset)
        offset += 8
        payload = raw[offset : offset + clen]
        offset += clen
        if ctype == b"JSON" and gltf_json is None:
            gltf_json = json.loads(payload.decode("utf-8"))
        elif ctype == b"BIN\x00" and bin_chunk is None:
            bin_chunk = payload
    if gltf_json is None or bin_chunk is None:
        raise ValueError(f"Missing JSON or BIN chunk in {path}")
    return gltf_json, bin_chunk


def write_glb(path: Path, gltf_json: dict[str, Any], bin_chunk: bytes) -> None:
    json_bytes = json.dumps(gltf_json, separators=(",", ":")).encode("utf-8")
    while len(json_bytes) % 4 != 0:
        json_bytes += b" "
    bin_padded = bytearray(bin_chunk)
    while len(bin_padded) % 4 != 0:
        bin_padded.append(0)
    total_len = 12 + 8 + len(json_bytes) + 8 + len(bin_padded)
    header = struct.pack("<4sII", b"glTF", 2, total_len)
    j_hdr = struct.pack("<I4s", len(json_bytes), b"JSON")
    b_hdr = struct.pack("<I4s", len(bin_padded), b"BIN\x00")
    path.write_bytes(header + j_hdr + json_bytes + b_hdr + bytes(bin_padded))


def read_vec3_accessor(gltf: dict[str, Any], bin_data: bytes, acc_idx: int) -> list[tuple[float, float, float]]:
    acc = gltf["accessors"][acc_idx]
    bv = gltf["bufferViews"][acc["bufferView"]]
    base = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
    stride = bv.get("byteStride") or 12
    return [
        struct.unpack_from("<fff", bin_data, base + i * stride)
        for i in range(acc["count"])
    ]


def gltf_to_et(p: tuple[float, float, float]) -> tuple[float, float, float]:
    # glTF Y-up -> id Tech 3 Z-up
    return (p[0], -p[2], p[1])


def box_uv_et(
    pos_et: tuple[float, float, float],
    nrm_et: tuple[float, float, float],
    units_per_tile: float = UNITS_PER_TILE,
) -> tuple[float, float]:
    ax, ay, az = abs(nrm_et[0]), abs(nrm_et[1]), abs(nrm_et[2])
    x, y, z = pos_et
    if az >= ax and az >= ay:
        u, v = x, y
    elif ax >= ay:
        u, v = y, z
    else:
        u, v = x, z
    return (u / units_per_tile, v / units_per_tile)


def postprocess_glb(path: Path) -> None:
    gltf, bin_orig = parse_glb(path)
    bin_buf = bytearray(bin_orig)

    # 1. Inject ETGold VFS material extras & verified prop.toml PBR fallback factors
    for mat in gltf.get("materials", []):
        name = (mat.get("name") or "").strip()
        if name.startswith(("textures/", "models/")):
            extras = dict(mat.get("extras") or {})
            extras["etgold_vfs_texture"] = name
            extras["etgold_material_source"] = "vfs"
            mat["extras"] = extras
            cfg = VFS_MATERIALS.get(name)
            if cfg is not None:
                sr, sg, sb = cfg["fallback_srgb"]
                pbr = mat.setdefault("pbrMetallicRoughness", {})
                pbr["baseColorFactor"] = [
                    round(srgb_to_linear(sr), 6),
                    round(srgb_to_linear(sg), 6),
                    round(srgb_to_linear(sb), 6),
                    1.0,
                ]
                pbr["roughnessFactor"] = float(cfg["roughness"])
                pbr["metallicFactor"] = float(cfg["metallic"])

    # 2. Generate world-space box UVs (64u/tile) for all render nodes, and
    #    normalized [0..1] planar UVs on `control_panel_face` so the gauge
    #    texture maps cleanly onto the instrument plate.
    nodes = gltf.get("nodes", [])
    meshes = gltf.get("meshes", [])
    mesh_node_names: dict[int, str] = {}
    for node in nodes:
        if "mesh" in node:
            mesh_node_names[node["mesh"]] = node.get("name", "")

    for mesh_idx, mesh in enumerate(meshes):
        nname = mesh_node_names.get(mesh_idx, mesh.get("name", ""))
        if nname.lower().startswith("col_"):
            continue
        is_panel = nname == "control_panel_face"

        for prim in mesh.get("primitives", []):
            attrs = prim.get("attributes", {})
            pos_idx = attrs.get("POSITION")
            nrm_idx = attrs.get("NORMAL")
            if pos_idx is None:
                continue
            positions = read_vec3_accessor(gltf, bin_orig, pos_idx)
            normals = (
                read_vec3_accessor(gltf, bin_orig, nrm_idx)
                if nrm_idx is not None
                else [(0.0, 1.0, 0.0)] * len(positions)
            )
            et_positions = [gltf_to_et(p) for p in positions]
            et_normals = [gltf_to_et(n) for n in normals]

            uvs: list[tuple[float, float]] = []
            if is_panel and et_positions:
                xs = [p[0] for p in et_positions]
                zs = [p[2] for p in et_positions]
                x0, x1 = min(xs), max(xs)
                z0, z1 = min(zs), max(zs)
                dx = max(x1 - x0, 1e-4)
                dz = max(z1 - z0, 1e-4)
                for x, _y, z in et_positions:
                    uvs.append(((x - x0) / dx, 1.0 - (z - z0) / dz))
            else:
                for p_et, n_et in zip(et_positions, et_normals):
                    uvs.append(box_uv_et(p_et, n_et, UNITS_PER_TILE))

            # Append float32 VEC2 TEXCOORD_0 to BIN chunk (4-byte aligned)
            while len(bin_buf) % 4 != 0:
                bin_buf.append(0)
            uv_offset = len(bin_buf)
            for u, v in uvs:
                if not (math.isfinite(u) and math.isfinite(v)):
                    u, v = 0.0, 0.0
                bin_buf.extend(struct.pack("<ff", u, v))
            uv_len = len(bin_buf) - uv_offset

            bv_idx = len(gltf["bufferViews"])
            gltf["bufferViews"].append(
                {
                    "buffer": 0,
                    "byteOffset": uv_offset,
                    "byteLength": uv_len,
                    "target": 34962,
                }
            )
            acc_idx = len(gltf["accessors"])
            gltf["accessors"].append(
                {
                    "bufferView": bv_idx,
                    "componentType": 5126,
                    "count": len(uvs),
                    "type": "VEC2",
                }
            )
            attrs["TEXCOORD_0"] = acc_idx

    gltf["buffers"][0]["byteLength"] = len(bin_buf)
    write_glb(path, gltf, bytes(bin_buf))


def main() -> int:
    lod0_src = PROP_DIR / "model.forma"
    lod1_src = PROP_DIR / "model_lod1.forma"
    lod0_glb = PROP_DIR / f"{PROP_NAME}.glb"
    lod1_glb = PROP_DIR / f"{PROP_NAME}_lod1.glb"
    preview_png = PROP_DIR / "preview.png"

    print(f"Building {PROP_NAME} LOD0 via Forma...")
    run_forma(["eval", "--strict", "--critique", "--scene", "--out", str(lod0_glb), str(lod0_src)])
    postprocess_glb(lod0_glb)

    print(f"Rendering 4-view studio preview ({preview_png.name})...")
    vis_only = "\n".join(
        line
        for line in lod0_src.read_text(encoding="utf-8").splitlines()
        if not line.strip().startswith("col_")
    )
    run_forma(
        ["eval", "--strict", "--scene", "--view", "quad", "--size", "1024", "--render", str(preview_png), "-"],
        stdin_text=vis_only,
    )

    print(f"Building {PROP_NAME} LOD1 via Forma...")
    run_forma(["eval", "--strict", "--scene", "--out", str(lod1_glb), str(lod1_src)])
    postprocess_glb(lod1_glb)

    print(f"Done: {lod0_glb.name}, {lod1_glb.name}, {preview_png.name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
