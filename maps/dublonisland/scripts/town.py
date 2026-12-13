"""Dublon Town plots shared by the terrain and entity generators.

Shop coordinates are the foundation centre. The counter faces local -Y.
"""

from typing import NamedTuple


class Shop(NamedTuple):
    use: str
    x: int
    y: int
    yaw: int

    def point(self, x, y):
        turn = 1 if self.yaw == 0 else -1
        return self.x + turn * x, self.y + turn * y


SHOPS = (
    Shop("grocer", 600, -4400, 0),
    Shop("post", 1400, -4000, 0),
    Shop("dispensary", 2200, -4400, 0),
    Shop("repair", 800, -5100, 180),
    Shop("lodging", 2200, -5100, 180),
)
