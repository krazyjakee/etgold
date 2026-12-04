//! GPU `bevy_ui` material and procedural vector sprites for the native HUD compass minimap.
//!
//! Renders the circular or square map viewport, rotated & zoomed `levelshots/<map>_cc` texture
//! clipped strictly to its `[0, 1]^2` UV extent, subtle player FOV view cone, and anti-aliased
//! 1 px border ring in a single GPU fragment shader pass (zero CPU polygon clipping or mesh
//! rebuilds per frame).

use bevy::asset::uuid_handle;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::ui_render::prelude::UiMaterial;
use glam::Vec2;

use crate::ui::command_map::{MapCoords, MapProjection, rotate};
use crate::ui::vfs_assets::build_alpha_weighted_mip_image;

/// Stable handle of the embedded `compass_map.wgsl` `UiMaterial` fragment shader.
pub const COMPASS_MAP_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000002104");

/// [`CompassMapUniform`] flag: square compass (`cg_compassStyle & COMPASS_SQUARE`).
pub const COMPASS_MAT_FLAG_SQUARE: u32 = 1 << 0;
/// [`CompassMapUniform`] flag: `levelshot` texture is bound and `coords` are valid.
pub const COMPASS_MAT_FLAG_HAS_LEVELSHOT: u32 = 1 << 1;
/// [`CompassMapUniform`] flag: render the local player's translucent FOV view cone.
pub const COMPASS_MAT_FLAG_DRAW_FOV: u32 = 1 << 2;
/// [`CompassMapUniform`] flag: render the subtle 8x8 fallback grid (north-up square without art).
pub const COMPASS_MAT_FLAG_DRAW_GRID: u32 = 1 << 3;

/// Embedded WGSL fragment shader for [`CompassMapMaterial`].
pub const COMPASS_MAP_SHADER_SOURCE: &str = r#"
struct CompassMapParams {
    // xy = normalized levelshot UV at quad center, zw = quad size (px).
    uv_center_and_size: vec4<f32>,
    // xy = d(map_uv)/d(quad_u), zw = d(map_uv)/d(quad_v).
    uv_basis: vec4<f32>,
    // xy = unit screen-space player forward dir (y-down), z = FOV cone length (px), w = alpha.
    fov_dir_len: vec4<f32>,
    // x = COMPASS_MAT_FLAG_* bitmask.
    flags: vec4<u32>,
};

@group(1) @binding(0)
var<uniform> params: CompassMapParams;
@group(1) @binding(1)
var levelshot_tex: texture_2d<f32>;
@group(1) @binding(2)
var levelshot_sampler: sampler;

const FLAG_SQUARE: u32 = 1u;
const FLAG_HAS_LEVELSHOT: u32 = 2u;
const FLAG_DRAW_FOV: u32 = 4u;
const FLAG_DRAW_GRID: u32 = 8u;

// Half FOV = 36 degrees.
const COS_HALF_FOV: f32 = 0.80901699;
const SIN_HALF_FOV: f32 = 0.58778525;

// `#10140f` in linear RGB.
const MASK_LIN: vec3<f32> = vec3<f32>(0.00518, 0.00700, 0.00478);
// `#253022` in linear RGB.
const GRID_LIN: vec3<f32> = vec3<f32>(0.01850, 0.02956, 0.01599);
// `rgb(220, 224, 210)` in linear RGB.
const FOV_LIN: vec3<f32> = vec3<f32>(0.71569, 0.74540, 0.64448);
// `rgb(128, 128, 128)` in linear RGB.
const BORDER_LIN: vec3<f32> = vec3<f32>(0.21586, 0.21586, 0.21586);

@fragment
fn fragment(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let flags = params.flags.x;
    let size_px = max(params.uv_center_and_size.zw, vec2<f32>(1.0));
    let centered = uv - vec2<f32>(0.5);
    let p = centered * size_px;
    let map_uv = params.uv_center_and_size.xy
        + params.uv_basis.xy * centered.x
        + params.uv_basis.zw * centered.y;

    // Sample unconditionally for uniform control flow across all GPU backends.
    let sampled = textureSample(
        levelshot_tex,
        levelshot_sampler,
        clamp(map_uv, vec2<f32>(0.0), vec2<f32>(1.0)),
    );
    let in_uv = map_uv.x >= 0.0 && map_uv.x <= 1.0 && map_uv.y >= 0.0 && map_uv.y <= 1.0;

    var base_rgb = MASK_LIN;
    if (flags & FLAG_HAS_LEVELSHOT) != 0u && in_uv {
        base_rgb = mix(MASK_LIN, sampled.rgb, sampled.a);
    } else if (flags & FLAG_DRAW_GRID) != 0u {
        let cell = fract(uv * 8.0);
        let px_step = 8.0 / size_px;
        let on_line = cell.x < px_step.x || cell.y < px_step.y;
        base_rgb = select(MASK_LIN, GRID_LIN, on_line);
    }

    let dist = length(p);
    let cone_len = params.fov_dir_len.z;
    if (flags & FLAG_DRAW_FOV) != 0u && cone_len > 1.0 && dist > 0.5 && dist <= cone_len + 1.5 {
        let dir = params.fov_dir_len.xy;
        let perp = vec2<f32>(-dir.y, dir.x);
        let along = dot(p, dir);
        let side = abs(dot(p, perp));
        let d_side = side * COS_HALF_FOV - along * SIN_HALF_FOV;
        let d_rad = dist - cone_len;
        let fwd = smoothstep(0.0, 1.0, along);
        let fill_cov = (1.0 - smoothstep(-0.6, 0.6, max(d_side, d_rad))) * fwd;
        let edge_cov = (1.0 - smoothstep(0.3, 1.0, abs(d_side)))
            * (1.0 - smoothstep(-0.5, 0.5, d_rad))
            * fwd;
        let fill_a = fill_cov * (26.0 / 255.0);
        let edge_a = edge_cov * (48.0 / 255.0);
        base_rgb = mix(base_rgb, FOV_LIN, fill_a);
        base_rgb = mix(base_rgb, FOV_LIN, edge_a);
    }

    // Analytical SDF for circular or square compass interior + 1 px rim stroke.
    var d: f32;
    if (flags & FLAG_SQUARE) != 0u {
        let half_ext = max(size_px * 0.5 - vec2<f32>(1.0), vec2<f32>(0.5));
        let q = abs(p) - half_ext;
        d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0);
    } else {
        let radius = max(min(size_px.x, size_px.y) * 0.5 - 1.0, 0.5);
        d = dist - radius;
    }

    let alpha = clamp(params.fov_dir_len.w, 0.0, 1.0);
    let in_a = (1.0 - smoothstep(-0.5, 0.5, d)) * alpha;
    let in_rgb = base_rgb * in_a;

    let b_a = (1.0 - smoothstep(0.25, 1.0, abs(d))) * (160.0 / 255.0);
    let b_rgb = BORDER_LIN * b_a;

    // Porter-Duff: border over interior.
    let out_rgb = b_rgb + in_rgb * (1.0 - b_a);
    let out_a = b_a + in_a * (1.0 - b_a);
    if out_a <= 0.0005 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(out_rgb / out_a, out_a);
}
"#;

/// GPU parameters of [`CompassMapMaterial`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct CompassMapUniform {
    /// `xy` = levelshot UV at quad center, `zw` = quad size in logical pixels.
    pub uv_center_and_size: Vec4,
    /// `xy` = `d(map_uv)/d(quad_u)`, `zw` = `d(map_uv)/d(quad_v)`.
    pub uv_basis: Vec4,
    /// `xy` = unit screen-space player forward direction (y-down), `z` = FOV cone length (px),
    /// `w` = map alpha (`0..=1`).
    pub fov_dir_len: Vec4,
    /// `x` = `COMPASS_MAT_FLAG_*` bitmask.
    pub flags: UVec4,
}

impl CompassMapUniform {
    /// Builds the GPU uniform from the current compass projection, map coordinates, quad size,
    /// player yaw, and visual flags.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_projection(
        proj: &MapProjection,
        coords: Option<&MapCoords>,
        size_px: Vec2,
        has_levelshot: bool,
        square: bool,
        player_yaw_deg: Option<f32>,
        alpha: f32,
    ) -> Self {
        let size = size_px.max(Vec2::ONE);
        let (uv_center, uv_dx, uv_dy) = if let Some(c) = coords {
            let uv_c = c.world_to_norm(proj.center_world);
            let scale_world = c.scale();
            let dx_world = rotate(Vec2::new(size.x, 0.0), -proj.rotation) / proj.scale;
            let dy_world = rotate(Vec2::new(0.0, size.y), -proj.rotation) / proj.scale;
            (uv_c, dx_world * scale_world, dy_world * scale_world)
        } else {
            (Vec2::splat(0.5), Vec2::ZERO, Vec2::ZERO)
        };

        let (fov_dir, cone_len, draw_fov) = if let Some(yaw_deg) = player_yaw_deg {
            let yaw_rad = yaw_deg.to_radians();
            let raw = proj.world_dir_to_screen(Vec2::new(yaw_rad.cos(), yaw_rad.sin()));
            let dir = if raw.length_squared() > 1e-6 {
                raw.normalize()
            } else {
                Vec2::NEG_Y
            };
            let len = if square {
                (size.x * 0.09).clamp(18.0, 46.0)
            } else {
                (size.x.min(size.y) * 0.5 * 0.44).clamp(16.0, 48.0)
            };
            (dir, len, true)
        } else {
            (Vec2::NEG_Y, 0.0, false)
        };

        let mut flags = 0_u32;
        if square {
            flags |= COMPASS_MAT_FLAG_SQUARE;
        }
        if has_levelshot && coords.is_some() {
            flags |= COMPASS_MAT_FLAG_HAS_LEVELSHOT;
        }
        if draw_fov {
            flags |= COMPASS_MAT_FLAG_DRAW_FOV;
        }
        if square && !(has_levelshot && coords.is_some()) && proj.rotation == 0.0 {
            flags |= COMPASS_MAT_FLAG_DRAW_GRID;
        }

        Self {
            uv_center_and_size: Vec4::new(uv_center.x, uv_center.y, size.x, size.y),
            uv_basis: Vec4::new(uv_dx.x, uv_dx.y, uv_dy.x, uv_dy.y),
            fov_dir_len: Vec4::new(fov_dir.x, fov_dir.y, cone_len, alpha.clamp(0.0, 1.0)),
            flags: UVec4::new(flags, 0, 0, 0),
        }
    }

    /// Evaluates the levelshot UV at normalized quad coordinate `quad_uv` in `[0, 1]^2`.
    #[must_use]
    pub fn sample_map_uv(&self, quad_uv: Vec2) -> Vec2 {
        let centered = quad_uv - Vec2::splat(0.5);
        Vec2::new(self.uv_center_and_size.x, self.uv_center_and_size.y)
            + Vec2::new(self.uv_basis.x, self.uv_basis.y) * centered.x
            + Vec2::new(self.uv_basis.z, self.uv_basis.w) * centered.y
    }
}

/// `bevy_ui` material drawing the circular / square compass map background, levelshot texture,
/// player FOV cone, and 1 px perimeter ring on the GPU.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct CompassMapMaterial {
    /// Projection, shape, FOV cone, and flag parameters.
    #[uniform(0)]
    pub params: CompassMapUniform,
    /// `levelshots/<map>_cc` texture (ignored when `COMPASS_MAT_FLAG_HAS_LEVELSHOT` is clear).
    #[texture(1)]
    #[sampler(2)]
    pub levelshot: Option<Handle<Image>>,
}

impl UiMaterial for CompassMapMaterial {
    fn fragment_shader() -> ShaderRef {
        COMPASS_MAP_SHADER_HANDLE.into()
    }
}

/// Registers the embedded `compass_map.wgsl` shader under [`COMPASS_MAP_SHADER_HANDLE`].
pub(crate) fn register_compass_map_shader(app: &mut App) {
    crate::render::shader_reload::register_embedded_shader(
        app,
        &COMPASS_MAP_SHADER_HANDLE,
        "compass_map.wgsl",
        "embedded://etgold_client/compass_map.wgsl",
        crate::render::shader_reload::ShaderKind::Wgsl,
        COMPASS_MAP_SHADER_SOURCE,
    );
}

/// Procedural vector icons built once at startup for the native `bevy_ui` compass.
#[derive(Resource, Clone)]
pub struct CompassProceduralArt {
    /// Upward-pointing white triangle with dark outline (tinted & rotated for players).
    pub player_arrow: Handle<Image>,
    /// Upward-pointing compact directional chevron (tinted & rotated for rim objective beacons).
    pub rim_chevron: Handle<Image>,
}

/// Exact signed distance to a 2D triangle (negative inside, positive outside).
fn sd_triangle(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> f32 {
    let e0 = b - a;
    let e1 = c - b;
    let e2 = a - c;
    let v0 = p - a;
    let v1 = p - b;
    let v2 = p - c;
    let pq0 = v0 - e0 * (v0.dot(e0) / e0.dot(e0)).clamp(0.0, 1.0);
    let pq1 = v1 - e1 * (v1.dot(e1) / e1.dot(e1)).clamp(0.0, 1.0);
    let pq2 = v2 - e2 * (v2.dot(e2) / e2.dot(e2)).clamp(0.0, 1.0);
    let s = (e0.x * e2.y - e0.y * e2.x).signum();
    let d0 = Vec2::new(pq0.dot(pq0), s * (v0.x * e0.y - v0.y * e0.x));
    let d1 = Vec2::new(pq1.dot(pq1), s * (v1.x * e1.y - v1.y * e1.x));
    let d2 = Vec2::new(pq2.dot(pq2), s * (v2.x * e2.y - v2.y * e2.x));
    let d = d0.min(d1).min(d2);
    -d.x.sqrt() * d.y.signum()
}

/// Renders an anti-aliased white-fill, black-outline SDF triangle into a mipmapped Bevy `Image`.
fn procedural_triangle_image(size: u32, a: Vec2, b: Vec2, c: Vec2, outline_px: f32) -> Image {
    let half = size as f32 * 0.5;
    let aa = 1.15_f32;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    let pa = a * half;
    let pb = b * half;
    let pc = c * half;
    for y in 0..size {
        for x in 0..size {
            let p = Vec2::new(x as f32 + 0.5 - half, y as f32 + 0.5 - half);
            let d_fill = sd_triangle(p, pa, pb, pc);
            let d_outer = d_fill - outline_px;
            let fill_cov = (0.5 - d_fill / aa).clamp(0.0, 1.0);
            let outer_cov = (0.5 - d_outer / aa).clamp(0.0, 1.0);
            let out_a = (outer_cov - fill_cov).max(0.0);
            let total_a = fill_cov + out_a;
            if total_a <= 0.002 {
                data.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let shade = ((fill_cov * 255.0) / total_a)
                .clamp(0.0, 255.0)
                .round() as u8;
            let alpha = (total_a * 255.0).clamp(0.0, 255.0).round() as u8;
            data.extend_from_slice(&[shade, shade, shade, alpha]);
        }
    }
    let rgba = image::RgbaImage::from_raw(size, size, data).expect("exact triangle RGBA buffer");
    build_alpha_weighted_mip_image(rgba)
}

/// Builds the upward-pointing white player arrow texture with a dark outline (32x32).
#[must_use]
pub fn procedural_player_arrow_image() -> Image {
    procedural_triangle_image(
        32,
        Vec2::new(0.0, -0.78),
        Vec2::new(0.56, 0.48),
        Vec2::new(-0.56, 0.48),
        2.2,
    )
}

/// Builds the upward-pointing directional rim-beacon chevron texture (32x32).
#[must_use]
pub fn procedural_rim_chevron_image() -> Image {
    procedural_triangle_image(
        32,
        Vec2::new(0.0, -0.72),
        Vec2::new(0.62, 0.52),
        Vec2::new(-0.62, 0.52),
        2.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compass_uniform_uv_transform_matches_projection_corners() {
        let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
        let size = Vec2::new(100.0, 100.0);
        let center = Vec2::new(50.0, 50.0);
        for north_up in [false, true] {
            for yaw in [0.0_f32, 45.0, 90.0, 215.0] {
                let proj = MapProjection::automap(
                    &coords,
                    center,
                    size,
                    Vec2::new(512.0, -256.0),
                    5.0,
                    yaw,
                    north_up,
                );
                let u = CompassMapUniform::from_projection(
                    &proj,
                    Some(&coords),
                    size,
                    true,
                    false,
                    Some(yaw),
                    1.0,
                );
                for quad_uv in [
                    Vec2::new(0.5, 0.5),
                    Vec2::new(0.0, 0.0),
                    Vec2::new(1.0, 0.0),
                    Vec2::new(0.25, 0.75),
                ] {
                    let px = quad_uv * size;
                    let expected = coords.world_to_norm(proj.screen_to_world(px));
                    let got = u.sample_map_uv(quad_uv);
                    assert!(
                        (expected - got).length() < 1e-4,
                        "mismatch at uv={quad_uv:?} yaw={yaw} north_up={north_up}: \
                         expected {expected:?} got {got:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn procedural_arrow_and_chevron_render_nonempty_centered_shapes() {
        for img in [
            procedural_player_arrow_image(),
            procedural_rim_chevron_image(),
        ] {
            assert_eq!(img.width(), 32);
            assert_eq!(img.height(), 32);
            let bytes = img.data.as_ref().expect("mipmapped image bytes");
            // Center pixel (16, 16) lies inside the triangle: opaque white.
            let idx = (16 * 32 + 16) * 4;
            assert!(bytes[idx + 3] > 200);
            assert!(bytes[idx] > 200);
            // Corner pixel (0, 0) lies outside: transparent.
            assert_eq!(bytes[3], 0);
        }
    }
}
