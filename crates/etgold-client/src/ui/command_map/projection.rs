//! Command-map / automap screen-space projection and polygon UV clipping.

use glam::Vec2;

use super::MapCoords;

/// World XY → screen pixels for one map view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapProjection {
    /// Screen position of [`Self::center_world`].
    pub center_px: Vec2,
    /// World point drawn at the view centre.
    pub center_world: Vec2,
    /// Signed screen pixels per world unit along world X / Y (Y is negative for north-up).
    pub scale: Vec2,
    /// Screen rotation in radians (positive = clockwise on a y-down screen).
    pub rotation: f32,
}

impl MapProjection {
    /// The whole map stretched onto `min..min + size` (`CG_DrawMap` without a scissor).
    #[must_use]
    pub fn full_map(coords: &MapCoords, min: Vec2, size: Vec2) -> Self {
        Self {
            center_px: min + size * 0.5,
            center_world: (coords.mins + coords.maxs) * 0.5,
            scale: size / (coords.maxs - coords.mins),
            rotation: 0.0,
        }
    }

    /// `CG_DrawAutoMap`: centred on `player`, `hypot(w, h) * zoom` pixels per map width, rotated
    /// so the view yaw points up unless `north_up`.
    #[must_use]
    pub fn automap(
        coords: &MapCoords,
        center_px: Vec2,
        size: Vec2,
        player: Vec2,
        zoom: f32,
        yaw_deg: f32,
        north_up: bool,
    ) -> Self {
        let px_per_map = size.length() * zoom;
        Self {
            center_px,
            center_world: player,
            scale: Vec2::splat(px_per_map) / (coords.maxs - coords.mins),
            rotation: if north_up {
                0.0
            } else {
                compass_rotation_deg(yaw_deg).to_radians()
            },
        }
    }

    /// World XY → screen pixel.
    #[must_use]
    pub fn world_to_screen(&self, p: Vec2) -> Vec2 {
        self.center_px
            + rotate(
                self.world_dir_to_screen_unrotated(p - self.center_world),
                self.rotation,
            )
    }

    /// Screen pixel → world XY.
    #[must_use]
    pub fn screen_to_world(&self, px: Vec2) -> Vec2 {
        let s = rotate(px - self.center_px, -self.rotation);
        self.center_world + s / self.scale
    }

    /// Screen-space direction (not normalized) of a world-space direction.
    #[must_use]
    pub fn world_dir_to_screen(&self, d: Vec2) -> Vec2 {
        rotate(self.world_dir_to_screen_unrotated(d), self.rotation)
    }

    fn world_dir_to_screen_unrotated(&self, d: Vec2) -> Vec2 {
        d * self.scale
    }
}

/// Map rotation for a rotating compass: `yaw - 90` (`CG_RotateMapEntCoordinatePoint`).
#[must_use]
pub fn compass_rotation_deg(yaw_deg: f32) -> f32 {
    yaw_deg - 90.0
}

/// Rotates a y-down screen vector clockwise by `rad`.
#[must_use]
pub fn rotate(v: Vec2, rad: f32) -> Vec2 {
    let (s, c) = rad.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Sutherland–Hodgman clip of a convex `(screen, uv)` polygon to `0 <= u, v <= 1`, so the map
/// image is never smeared outside its own extent.
#[must_use]
pub fn clip_to_unit_uv(poly: &[(Vec2, Vec2)]) -> Vec<(Vec2, Vec2)> {
    let mut out = Vec::new();
    clip_to_unit_uv_into(poly, &mut out, &mut Vec::new());
    out
}

/// [`clip_to_unit_uv`] into reusable buffers: the result lands in `out`, `tmp` is ping-pong
/// scratch (no per-call allocation once both have grown).
pub fn clip_to_unit_uv_into(
    poly: &[(Vec2, Vec2)],
    out: &mut Vec<(Vec2, Vec2)>,
    tmp: &mut Vec<(Vec2, Vec2)>,
) {
    let planes: [(usize, f32, bool); 4] = [
        (0, 0.0, true),
        (0, 1.0, false),
        (1, 0.0, true),
        (1, 1.0, false),
    ];
    out.clear();
    out.extend_from_slice(poly);
    for (axis, bound, keep_greater) in planes {
        let inside = |uv: Vec2| {
            if keep_greater {
                uv[axis] >= bound
            } else {
                uv[axis] <= bound
            }
        };
        std::mem::swap(out, tmp);
        out.clear();
        let input = &*tmp;
        let n = input.len();
        for i in 0..n {
            let cur = input[i];
            let prev = input[(i + n - 1) % n];
            let (ci, pi) = (inside(cur.1), inside(prev.1));
            if ci != pi {
                let t = (bound - prev.1[axis]) / (cur.1[axis] - prev.1[axis]);
                out.push((prev.0.lerp(cur.0, t), prev.1.lerp(cur.1, t)));
            }
            if ci {
                out.push(cur);
            }
        }
        if out.is_empty() {
            break;
        }
    }
}

/// Spawn flag hit test (`CG_CommandCentreSpawnPointClick`): first flag whose `half`-sized box
/// contains `click`.
#[must_use]
pub fn hit_spawn(flags: &[(u8, Vec2)], click: Vec2, half: f32) -> Option<u8> {
    flags
        .iter()
        .find(|(_, p)| (click - *p).abs().max_element() <= half)
        .map(|(id, _)| *id)
}
