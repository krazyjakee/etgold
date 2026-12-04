//! Seamless `.egw` terrain vertex normals across tile borders (#85).
//!
//! [`EgwHeightfieldTileData::sample_normal_at_uv`] only sees its own tile, so on a tile's border
//! row it falls back to a one-sided difference while the neighbouring tile does the same from the
//! other side: the two tiles' shared vertices get different normals and the lighting shows a hard
//! line along every tile boundary at grazing angles. [`world_terrain_normal`] takes the central
//! difference through the neighbouring tile's samples instead (falling back to the one-sided
//! difference only at the world's outer edge or next to a missing tile), so both tiles compute the
//! same normal for the same world point. All maths stays in id Tech 3 Z-up.

use bevy::prelude::*;
use etgold_bsp::{EgwHeightfieldTile, EgwHeightfieldTileData};

/// Slack (Quake units) when deciding whether a world point lies on a neighbouring tile, so points
/// exactly on a shared border always find a tile despite `f32` rounding.
const TILE_EDGE_SLACK: f32 = 0.5;

/// World-space terrain height at `(x, y)` from the first tile in `world_tiles` whose footprint
/// contains the point (within [`TILE_EDGE_SLACK`]); `None` outside every tile.
#[must_use]
pub fn sample_world_height(
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    x: f32,
    y: f32,
) -> Option<f32> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    world_tiles.iter().find_map(|(tile, data)| {
        let size = tile.tile_size;
        if !size.is_finite() || size <= 0.0 {
            return None;
        }
        let u = (x - tile.origin_xy[0]) / size;
        let v = (y - tile.origin_xy[1]) / size;
        let slack = TILE_EDGE_SLACK / size;
        let inside = (-slack..=1.0 + slack).contains(&u) && (-slack..=1.0 + slack).contains(&v);
        inside.then(|| data.sample_height_at_uv(u, v))
    })
}

/// Upward unit Z-up surface normal of `tile` at tile UV `(u, v)` from central height differences
/// one sample apart, reading across tile borders through `world_tiles` (every decoded tile of the
/// world, `tile` included or not). Without `world_tiles` (or at the world's outer edge) it matches
/// [`EgwHeightfieldTileData::sample_normal_at_uv`].
#[must_use]
pub fn world_terrain_normal(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    u: f32,
    v: f32,
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
) -> Vec3 {
    let size = tile.tile_size;
    if data.width < 2 || data.height < 2 || !size.is_finite() || size <= 0.0 {
        return Vec3::Z;
    }
    let u = if u.is_finite() {
        u.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let du = 1.0 / (data.width - 1) as f32;
    let dv = 1.0 / (data.height - 1) as f32;

    // Height one sample step away along tile UV: inside the tile from its own samples, past the
    // border from the neighbouring tile, else clamped to the border (one-sided difference).
    // Returns `(height, signed offset actually covered in UV)`.
    let sample = |su: f32, sv: f32, offset: f32| -> (f32, f32) {
        if (0.0..=1.0).contains(&su) && (0.0..=1.0).contains(&sv) {
            return (data.sample_height_at_uv(su, sv), offset);
        }
        let wx = tile.origin_xy[0] + su * size;
        let wy = tile.origin_xy[1] + sv * size;
        match sample_world_height(world_tiles, wx, wy) {
            Some(h) if h.is_finite() => (h, offset),
            _ => (
                data.sample_height_at_uv(su.clamp(0.0, 1.0), sv.clamp(0.0, 1.0)),
                0.0,
            ),
        }
    };

    let (h_xl, o_xl) = sample(u - du, v, -du);
    let (h_xh, o_xh) = sample(u + du, v, du);
    let (h_yl, o_yl) = sample(u, v - dv, -dv);
    let (h_yh, o_yh) = sample(u, v + dv, dv);
    let h_c = data.sample_height_at_uv(u, v);
    // A clamped side contributes the centre height at zero offset.
    let (h_xl, h_xh) = (
        if o_xl == 0.0 { h_c } else { h_xl },
        if o_xh == 0.0 { h_c } else { h_xh },
    );
    let (h_yl, h_yh) = (
        if o_yl == 0.0 { h_c } else { h_yl },
        if o_yh == 0.0 { h_c } else { h_yh },
    );
    let span_x = (o_xh - o_xl) * size;
    let span_y = (o_yh - o_yl) * size;
    let dh_dx = if span_x > 0.0 {
        (h_xh - h_xl) / span_x
    } else {
        0.0
    };
    let dh_dy = if span_y > 0.0 {
        (h_yh - h_yl) / span_y
    } else {
        0.0
    };
    let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
    if n == Vec3::ZERO || !n.is_finite() {
        Vec3::Z
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile_with(
        origin: [f32; 2],
        size: f32,
        res: u32,
        f: impl Fn(f32, f32) -> f32,
    ) -> (EgwHeightfieldTile, EgwHeightfieldTileData) {
        let (min_z, max_z) = (-512.0, 4096.0);
        let samples = (0..res * res)
            .map(|i| {
                let x = origin[0] + (i % res) as f32 / (res - 1) as f32 * size;
                let y = origin[1] + (i / res) as f32 / (res - 1) as f32 * size;
                let z = f(x, y).clamp(min_z, max_z);
                ((z - min_z) / (max_z - min_z) * f32::from(u16::MAX)).round() as u16
            })
            .collect();
        (
            EgwHeightfieldTile {
                origin_xy: origin,
                tile_size: size,
                resolution: res,
                min_z,
                max_z,
                height_path: String::new(),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
                layer_surface_flags: Vec::new(),
            },
            EgwHeightfieldTileData {
                width: res,
                height: res,
                min_z,
                max_z,
                samples,
            },
        )
    }

    #[test]
    fn border_normals_match_across_neighbouring_tiles() {
        let hill = |x: f32, y: f32| 800.0 + 600.0 * (x / 900.0).sin() * (y / 1300.0).cos();
        let world = vec![
            tile_with([0.0, 0.0], 4096.0, 65, hill),
            tile_with([4096.0, 0.0], 4096.0, 65, hill),
            tile_with([0.0, 4096.0], 4096.0, 65, hill),
        ];
        for k in 0..=64 {
            let t = k as f32 / 64.0;
            // Shared X border: right edge of tile 0 == left edge of tile 1.
            let a = world_terrain_normal(&world[0].0, &world[0].1, 1.0, t, &world);
            let b = world_terrain_normal(&world[1].0, &world[1].1, 0.0, t, &world);
            assert!(a.distance(b) < 1e-3, "x border {t}: {a} vs {b}");
            // Shared Y border: top edge of tile 0 == bottom edge of tile 2.
            let a = world_terrain_normal(&world[0].0, &world[0].1, t, 1.0, &world);
            let c = world_terrain_normal(&world[2].0, &world[2].1, t, 0.0, &world);
            assert!(a.distance(c) < 1e-3, "y border {t}: {a} vs {c}");
        }
        // Interior and outer-edge normals match the single-tile sampler.
        let (tile, data) = &world[0];
        for (u, v) in [(0.5, 0.5), (0.0, 0.3), (0.25, 0.0)] {
            let own = data.sample_normal_at_uv(u, v, tile.tile_size);
            let wide = world_terrain_normal(tile, data, u, v, &world);
            assert!(own.distance(wide) < 1e-4, "({u},{v}): {own} vs {wide}");
            assert!(world_terrain_normal(tile, data, u, v, &[]).distance(own) < 1e-4);
        }
        // Garbage never panics or yields non-finite normals.
        let n = world_terrain_normal(tile, data, f32::NAN, f32::INFINITY, &world);
        assert!(n.is_finite() && n.z > 0.0);
        assert_eq!(sample_world_height(&world, f32::NAN, 0.0), None);
        assert_eq!(sample_world_height(&world, -9000.0, 0.0), None);
    }
}
