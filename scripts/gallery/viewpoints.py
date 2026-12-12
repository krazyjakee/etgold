#!/usr/bin/env python3
"""Shared TSV parser for ETGold gallery viewpoints (`scripts/gallery/viewpoints.tsv`)."""

from __future__ import annotations

from pathlib import Path


def parse_vec3(raw: str, *, round_digits: int | None = 1) -> list[float]:
    parts = [float(p.strip()) for p in raw.split(",")]
    if len(parts) != 3:
        raise ValueError(f"expected 3 comma-separated floats, got {raw!r}")
    if round_digits is not None:
        return [round(v, round_digits) for v in parts]
    return parts


def load_viewpoints(
    path: Path,
    only: set[str] | None = None,
    *,
    round_coords: bool = True,
) -> list[dict[str, object]]:
    """Load viewpoint rows from a 9-column tab-separated viewpoints file."""
    rows: list[dict[str, object]] = []
    round_digits = 1 if round_coords else None
    for lineno, raw_line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        cols = raw_line.split("\t")
        if len(cols) < 9:
            raise ValueError(
                f"{path}:{lineno}: expected 9 tab-separated columns "
                f"(id, map, title, caption, source, cam_pos, cam_look, pitch, yaw), got {len(cols)}"
            )
        shot_id, map_name, title, caption, source, cam_pos, cam_look, pitch, yaw = [
            c.strip() for c in cols[:9]
        ]
        if only is not None and shot_id not in only:
            continue
        pos = parse_vec3(cam_pos, round_digits=round_digits)
        pitch_val = round(float(pitch), 1) if round_coords else float(pitch)
        yaw_val = round(float(yaw), 1) if round_coords else float(yaw)
        rows.append(
            {
                "id": shot_id,
                "map": map_name,
                "title": title,
                "caption": caption,
                "source": source,
                "cam_pos": pos,
                "pos": (pos[0], pos[1], pos[2]),
                "cam_look": cam_look,
                "pitch": pitch_val,
                "yaw": yaw_val,
            }
        )
    return rows
