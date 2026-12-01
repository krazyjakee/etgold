//! GPU SDF crosshair UI material (`crosshair.wgsl`) and its uniform.

use bevy::asset::uuid_handle;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::ui_render::prelude::UiMaterial;

use crate::ui::hud::rgba;

use super::{CustomCrosshair, CustomCrosshairStyle};

/// Stable handle of the embedded `crosshair.wgsl` GPU SDF UI material shader.
pub const CROSSHAIR_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000002102");
/// Embedded GPU SDF crosshair fragment shader source (WGSL).
pub const CROSSHAIR_SHADER_SOURCE: &str = include_str!("../../../assets/shaders/crosshair.wgsl");

/// [`CrosshairUniform`] flag: draw the four crosshair arms.
pub const CROSSHAIR_FLAG_HAS_CROSS: u32 = 1 << 0;
/// [`CrosshairUniform`] flag: draw the centre dot.
pub const CROSSHAIR_FLAG_HAS_DOT: u32 = 1 << 1;
/// [`CrosshairUniform`] flag: continuous full-cross intersection (`cg_customCrosshair 4`).
pub const CROSSHAIR_FLAG_FULL_CROSS: u32 = 1 << 2;
/// [`CrosshairUniform`] flag: rounded arm outlines (`cg_customCrosshairCrossOutlineRounded`).
pub const CROSSHAIR_FLAG_CROSS_ROUNDED: u32 = 1 << 3;
/// [`CrosshairUniform`] flag: circular dot & outline (`cg_customCrosshairDotOutlineRounded`).
pub const CROSSHAIR_FLAG_DOT_ROUNDED: u32 = 1 << 4;

fn color_to_linear_vec4(color: Color) -> Vec4 {
    let l = color.to_linear();
    Vec4::new(l.red, l.green, l.blue, l.alpha)
}

fn even_box_size(half_extent: f32) -> f32 {
    let raw = ((half_extent.max(0.0) + 4.0) * 2.0).ceil();
    let even = if (raw as i32) % 2 != 0 {
        raw + 1.0
    } else {
        raw
    };
    even.clamp(16.0, 1024.0)
}

/// GPU parameters of [`CrosshairMaterial`] (mirrors `CrosshairParams` in `crosshair.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct CrosshairUniform {
    /// `x` = quad box size (logical px), `y` = cross arm width (px), `z` = cross arm length (px),
    /// `w` = cross gap from centre to inner arm edge (px).
    pub cross_geom: Vec4,
    /// `x` = cross outline width (px), `y` = dot diameter (px), `z` = dot outline width (px),
    /// `w` = unused (`0.0`).
    pub dot_geom: Vec4,
    /// Linear RGBA of the cross arms.
    pub cross_color: Vec4,
    /// Linear RGBA of the cross outline.
    pub cross_outline_color: Vec4,
    /// Linear RGBA of the centre dot.
    pub dot_color: Vec4,
    /// Linear RGBA of the centre dot outline.
    pub dot_outline_color: Vec4,
    /// `x` = `CROSSHAIR_FLAG_*` bitmask.
    pub flags: UVec4,
}

impl CrosshairUniform {
    /// Builds the SDF uniform and even-pixel quad size for a resolved [`CustomCrosshairStyle`].
    #[must_use]
    pub fn from_custom_style(style: &CustomCrosshairStyle, px: f32) -> (Self, f32) {
        let w = (style.cross_width * px).max(0.0);
        let len = (style.cross_length * px).max(0.0);
        let co = (style.cross_outline_width * px).max(0.0);
        let gap = w * 0.5 + style.cross_gap * px;
        let dot_w = (style.dot_width * px).max(0.0);
        let dot_o = (style.dot_outline_width * px).max(0.0);
        let has_cross = style.kind.has_cross() && w > 0.01 && len > 0.01;
        let has_dot = style.kind.has_dot() && dot_w > 0.01;
        let full = style.kind == CustomCrosshair::FullCross;

        let cross_reach = if has_cross {
            (if full { w * 0.5 + len } else { gap + len }) + co
        } else {
            0.0
        };
        let dot_reach = if has_dot { dot_w * 0.5 + dot_o } else { 0.0 };
        let box_size = even_box_size(cross_reach.max(dot_reach));

        let mut flags = 0_u32;
        if has_cross {
            flags |= CROSSHAIR_FLAG_HAS_CROSS;
        }
        if has_dot {
            flags |= CROSSHAIR_FLAG_HAS_DOT;
        }
        if full {
            flags |= CROSSHAIR_FLAG_FULL_CROSS;
        }
        if style.cross_rounded {
            flags |= CROSSHAIR_FLAG_CROSS_ROUNDED;
        }
        if style.dot_rounded {
            flags |= CROSSHAIR_FLAG_DOT_ROUNDED;
        }

        let uniform = Self {
            cross_geom: Vec4::new(box_size, w, len, gap),
            dot_geom: Vec4::new(co, dot_w, dot_o, 0.0),
            cross_color: color_to_linear_vec4(rgba(style.cross_color)),
            cross_outline_color: color_to_linear_vec4(rgba(style.cross_outline_color)),
            dot_color: color_to_linear_vec4(rgba(style.dot_color)),
            dot_outline_color: color_to_linear_vec4(rgba(style.dot_outline_color)),
            flags: UVec4::new(flags, 0, 0, 0),
        };
        (uniform, box_size)
    }

    /// Builds the SDF uniform and even-pixel quad size for the procedural fallback crosshair
    /// (used when stock `pak0` crosshair shaders are unavailable).
    #[must_use]
    pub fn from_fallback(
        width: f32,
        length: f32,
        gap: f32,
        dot_width: f32,
        outline: f32,
        color: Color,
    ) -> (Self, f32) {
        let w = width.max(0.0);
        let len = length.max(0.0);
        let g = gap.max(0.0);
        let o = outline.max(0.0);
        let dot_w = dot_width.max(0.0);
        let has_cross = w > 0.01 && len > 0.01;
        let has_dot = dot_w > 0.01;

        let cross_reach = if has_cross { g + len + o } else { 0.0 };
        let dot_reach = if has_dot { dot_w * 0.5 + o } else { 0.0 };
        let box_size = even_box_size(cross_reach.max(dot_reach));

        let mut flags = CROSSHAIR_FLAG_CROSS_ROUNDED | CROSSHAIR_FLAG_DOT_ROUNDED;
        if has_cross {
            flags |= CROSSHAIR_FLAG_HAS_CROSS;
        }
        if has_dot {
            flags |= CROSSHAIR_FLAG_HAS_DOT;
        }

        let fill = color_to_linear_vec4(color);
        let outline_col = Vec4::new(0.0, 0.0, 0.0, (fill.w * 0.85).clamp(0.0, 0.9));
        let uniform = Self {
            cross_geom: Vec4::new(box_size, w, len, g),
            dot_geom: Vec4::new(o, dot_w, o, 0.0),
            cross_color: fill,
            cross_outline_color: outline_col,
            dot_color: fill,
            dot_outline_color: outline_col,
            flags: UVec4::new(flags, 0, 0, 0),
        };
        (uniform, box_size)
    }
}

/// `bevy_ui` material drawing crisp resolution-independent GPU SDF procedural crosshairs.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct CrosshairMaterial {
    /// Crosshair SDF geometry, colours and feature flags.
    #[uniform(0)]
    pub params: CrosshairUniform,
}

impl UiMaterial for CrosshairMaterial {
    fn fragment_shader() -> ShaderRef {
        CROSSHAIR_SHADER_HANDLE.into()
    }
}
