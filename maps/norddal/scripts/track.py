"""Shared C1-smooth mountain-bend railway centerline for Norddal.

Exact analytical piecewise Straight + 60-degree Circular Arc + Straight + 60-degree
Circular Arc + Straight geometry. Keep constants identical to
crates/etgold-server/src/vehicles/host/world_ents/norddal/track.rs.
"""

from math import cos, degrees, pi, radians, sin, sqrt

RAIL = 1792.0
CURVE_R = 4608.0
ARC_ANGLE = pi / 3.0  # 60 degrees
SQRT3_2 = sqrt(3.0) * 0.5

# Segment 1: East Station straight (heading -X, yaw = 0 deg)
START_X = 20480.0
START_Y = -9472.0
L1 = 5120.0  # (20480, -9472) -> (15360, -9472)

# Segment 2: South Mountain Bend (60 deg right turn around Katterat Peak)
C2_X = START_X - L1  # 15360.0
C2_Y = START_Y + CURVE_R  # -4864.0
L2 = CURVE_R * ARC_ANGLE  # 4825.4863...
P2_X = C2_X - CURVE_R * SQRT3_2  # 11369.3549...
P2_Y = C2_Y - CURVE_R * 0.5  # -7168.0

# Segment 3: Mount Norddal Cliff-Ledge straight (heading (-0.5, +sqrt(3)/2), yaw = -60 deg)
P3_Y = -CURVE_R * 0.5  # -2304.0
L3 = (P3_Y - P2_Y) / SQRT3_2  # 5616.4633...
P3_X = P2_X - 0.5 * L3  # 8561.1233...

# Segment 4: North Mountain Bend (60 deg left turn around Mount Norddal Peak onto Y = 0)
C4_X = P3_X - CURVE_R * SQRT3_2  # 4570.4782...
C4_Y = -CURVE_R  # -4608.0
L4 = CURVE_R * ARC_ANGLE  # 4825.4863...
P4_X = C4_X  # 4570.4782...
P4_Y = 0.0

# Segment 5: Bridge & Narvik Tunnel straight (heading -X, yaw = 0 deg, Y = 0)
FINISH_X = -7680.0
L5 = P4_X - FINISH_X  # 12250.4782...

S1 = L1
S2 = S1 + L2
S3 = S2 + L3
S4 = S3 + L4
TOTAL_TRAVEL = S4 + L5  # ~32,638 u (~1.02 km)

# Bridge span bounds along Segment 5 (straight at Y = 0).
WEST = -2880
EAST = 2880


def track_pose(s: float):
    """Return (x, y, yaw_deg) at arc-length `s` from locomotive nose start.

    `s` may be negative (eastward through Norddal Station behind the starting train)
    or greater than TOTAL_TRAVEL (westward into the Narvik tunnel run-out).
    `yaw_deg` follows ET convention where yaw=0 faces -X (nose at -X_local).
    """
    if s <= S1:
        return (START_X - s, START_Y, 0.0)
    if s <= S2:
        u = (s - S1) / CURVE_R
        return (C2_X - CURVE_R * sin(u), C2_Y - CURVE_R * cos(u), -degrees(u))
    if s <= S3:
        d = s - S2
        return (P2_X - 0.5 * d, P2_Y + SQRT3_2 * d, -60.0)
    if s <= S4:
        u = (s - S3) / CURVE_R
        phi = pi / 6.0 + u
        return (C4_X + CURVE_R * cos(phi), C4_Y + CURVE_R * sin(phi), -(60.0 - degrees(u)))
    d = s - S4
    return (P4_X - d, P4_Y, 0.0)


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
