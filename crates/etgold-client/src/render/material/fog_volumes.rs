//! Localized BSP fog volumes (`RB_CalcFogTexCoords`, #279) in material uniforms.

use bevy::prelude::*;

use super::*;
use crate::render::fog::FogVolume;

/// GPU form of the map's localized fog volumes (first [`Q3_MAX_FOG_VOLUMES`]).
#[must_use]
pub fn q3_fog_volume_uniforms(volumes: &[FogVolume]) -> Vec<Q3FogVolumeUniform> {
    volumes
        .iter()
        .take(Q3_MAX_FOG_VOLUMES)
        .map(Q3FogVolumeUniform::from_volume)
        .collect()
}

/// ET `R_CreateFogImage` texel (`16 x 16`, S = distance, T = depth) as an alpha in `0..=1`
/// (mirror of `q3_fog_texel` in `q3_enhanced.wgsl`).
#[must_use]
pub fn fog_image_texel(x: i32, y: i32) -> f32 {
    if x <= 0 {
        return 0.0;
    }
    if x >= 15 {
        return 1.0;
    }
    let a = (270.0 * (x as f32 / 16.0) * (y as f32 / 16.0)).floor();
    a.min(255.0) / 255.0
}

/// `tr.fogImage` sampled at `(s, t)` with `GL_LINEAR` / `GL_CLAMP_TO_EDGE` (mirror of
/// `q3_fog_image`).
#[must_use]
pub fn fog_image_alpha(s: f32, t: f32) -> f32 {
    let p = Vec2::new(s, t) * 16.0 - Vec2::splat(0.5);
    let i = p.floor();
    let f = p - i;
    let (x0, y0) = (i.x as i32, i.y as i32);
    let c = |v: i32| v.clamp(0, 15);
    let a = fog_image_texel(c(x0), c(y0)).lerp(fog_image_texel(c(x0 + 1), c(y0)), f.x);
    let b = fog_image_texel(c(x0), c(y0 + 1)).lerp(fog_image_texel(c(x0 + 1), c(y0 + 1)), f.x);
    a.lerp(b, f.y)
}
