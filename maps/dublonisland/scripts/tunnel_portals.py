"""Shared Dublon portal sockets and one-cell cliff transitions, in id Tech 3 units."""

import math
from dataclasses import dataclass


CELL = 64
MEDIUM = "tunnel_arch_portal_med"
LARGE = "tunnel_arch_portal_large"
CAVE = "cave_portal_basalt"


@dataclass(frozen=True)
class Portal:
    name: str
    x: int
    y: int
    floor: int
    yaw: int
    toe: int  # Grid line on the low side of the cliff, measured along the tunnel axis
    min_rim: int
    model: str = MEDIUM

    @property
    def along_x(self):
        return self.yaw in (0, 180)

    @property
    def inward(self):
        return -1 if self.yaw in (0, 90) else 1

    @property
    def center(self):
        return self.y if self.along_x else self.x

    @property
    def socket_depth(self):
        origin = self.x if self.along_x else self.y
        return (origin - self.toe) * self.inward + {MEDIUM: 80, LARGE: 96, CAVE: 64}[self.model]

    @property
    def opening(self):
        # Basalt jambs and lintels overlap the solid shell outside the walkable arch.
        return {MEDIUM: (74, 134), LARGE: (164, 212), CAVE: (58, 116)}[self.model]

    @property
    def span(self):
        half_width, _ = self.opening
        return (math.floor((self.center - half_width) / CELL) * CELL,
                math.ceil((self.center + half_width) / CELL) * CELL)

    def xy(self, depth, lateral):
        along = self.toe + depth * self.inward
        return (along, lateral) if self.along_x else (lateral, along)

    def bounds(self, pad=0):
        left, right = self.span
        x0, y0 = self.xy(0, left)
        x1, y1 = self.xy(CELL, right)
        return min(x0, x1) - pad, min(y0, y1) - pad, max(x0, x1) + pad, max(y0, y1) + pad


# GLB origins use the kit's rear sockets (80, 96 or 64 units behind the origin).
# The cliff crosses the throat. Keep its low edge outside the buried gallery.
PORTALS = (
    Portal("t1_south", -3824, 968, 128, 0, -3776, 468),
    Portal("t1_north", -6032, 2432, 128, 180, -6080, 468),
    Portal("t2_cavern_mouth", -9200, -13976, 74, 270, -14016, 460, LARGE),
    Portal("t2_exit", -7320, -13220, 160, 0, -7360, 508),
    Portal("t2_west_mouth", -9840, -14144, 74, 270, -14144, 408),
    Portal("t3_east", -12776, 5600, 384, 0, -12800, 708, CAVE),
    Portal("t3_se", -12416, 4440, 324, 0, -12416, 660, CAVE),
    Portal("t3_west", -14944, 5600, 324, 180, -14976, 660, CAVE),
    Portal("t4_south", -3600, 14304, 512, 270, 14272, 820),
    Portal("t4_citadel_exit", -4312, 15820, 720, 180, -4352, 1008),
)
