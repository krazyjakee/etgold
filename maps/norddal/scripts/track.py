"""Use the packed scenario's path for terrain, track and rolling stock."""

from math import cos, radians, sin
from pathlib import Path
import tomllib

with (Path(__file__).resolve().parents[1] / "scenario.toml").open("rb") as source:
    ESCORT = tomllib.load(source)["escort"]

START_X, START_Y, RAIL = ESCORT["start"]
TOTAL_TRAVEL = sum(length for length, _ in ESCORT["path"])
WEST = -2880
EAST = 2880


def track_pose(s: float):
    """Integrate circular segments and extend both end tangents for run-out."""
    x, y, yaw = START_X, START_Y, ESCORT["yaw"]
    for length, turn in ESCORT["path"]:
        if s <= 0:
            break
        step = min(s, length)
        angle = turn * step / length
        half = radians(angle) / 2
        chord = step if abs(half) < 1e-6 else step * sin(half) / half
        x -= chord * cos(radians(yaw) + half)
        y -= chord * sin(radians(yaw) + half)
        yaw += angle
        s -= step
    return x - s * cos(radians(yaw)), y - s * sin(radians(yaw)), yaw


def bend_centre(index):
    """The mountain terrain uses the two bend centres as landmarks."""
    length, turn = ESCORT["path"][index]
    x, y, yaw = track_pose(sum(d for d, _ in ESCORT["path"][:index]))
    radius = length / radians(turn)
    return x + radius * sin(radians(yaw)), y - radius * cos(radians(yaw))


C2_X, C2_Y = bend_centre(1)
C4_X, C4_Y = bend_centre(3)


def track_frame(s: float):
    """Return (x, y, fwd_x, fwd_y, right_x, right_y, yaw_deg) at arc-length `s`.

    `fwd` points in travel direction (local -X); `right` points to local +Y (north when yaw=0).
    """
    x, y, yaw = track_pose(s)
    rad = radians(yaw)
    # Local +X = (cos(yaw), sin(yaw)); travel forward = local -X = (-cos, -sin).
    fx, fy = -cos(rad), -sin(rad)
    # Local +Y (north when yaw=0) = (-sin(yaw), cos(yaw)).
    rx, ry = -sin(rad), cos(rad)
    return (x, y, fx, fy, rx, ry, yaw)


def sample_centerline(s_min=-3584.0, s_max=TOTAL_TRAVEL + 4800.0, step=64.0):
    """Sample polyline [(s, x, y, yaw_deg), ...] covering the entire railway bed."""
    pts = []
    s = s_min
    while s < s_max:
        x, y, yaw = track_pose(s)
        pts.append((s, x, y, yaw))
        s += step
    x, y, yaw = track_pose(s_max)
    pts.append((s_max, x, y, yaw))
    return pts
