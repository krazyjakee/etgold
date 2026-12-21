//! GPU scope / binocular optics material (`scope_reticle.wgsl`) and its uniform.

use bevy::asset::uuid_handle;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::ui_render::prelude::UiMaterial;
use etgold_cgame::{WeaponId, zoom_limits};

use crate::ui::hud::rgba;

use super::reticle::ScopeStyle;

/// `reticleShaderSimple`.
pub const RETICLE_SCOPE: &str = "gfx/misc/reticlesimple";
/// `binocShaderSimple`.
pub const RETICLE_BINOC: &str = "gfx/misc/binocsimple";

/// Stable handle of the embedded `scope_reticle.wgsl` GPU SDF optics shader.
pub const SCOPE_RETICLE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000002103");
/// Embedded GPU SDF sniper scope & binocular optics fragment shader source (WGSL).
pub const SCOPE_RETICLE_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/scope_reticle.wgsl");

/// [`ScopeReticleUniform`] mode: circular WWII rifle scope.
pub const SCOPE_MODE_SCOPE: u32 = 0;
/// [`ScopeReticleUniform`] mode: dual overlapping binocular lenses.
pub const SCOPE_MODE_BINOC: u32 = 1;

/// [`ScopeReticleUniform`] flag: draw the precision centre dot.
pub const SCOPE_FLAG_SHOW_DOT: u32 = 1 << 0;
/// [`ScopeReticleUniform`] flag: draw the etched variable-zoom rim arc gauge.
pub const SCOPE_FLAG_SHOW_ZOOM_ARC: u32 = 1 << 1;
/// [`ScopeReticleUniform`] flag: draw fine optical mil-stadia ticks.
pub const SCOPE_FLAG_SHOW_STADIA: u32 = 1 << 2;

/// True angular optical magnification (`tan(base_fov/2) / tan(zoom_fov/2)`).
#[must_use]
pub fn optical_magnification(base_fov_deg: f32, zoom_fov_deg: f32) -> f32 {
    let base = if base_fov_deg.is_finite() && base_fov_deg > 0.0 {
        base_fov_deg.clamp(40.0, 140.0)
    } else {
        90.0
    };
    let zoom = if zoom_fov_deg.is_finite() && zoom_fov_deg > 0.0 {
        zoom_fov_deg.clamp(1.0, 120.0)
    } else {
        20.0
    };
    ((base * 0.5).to_radians().tan() / (zoom * 0.5).to_radians().tan()).clamp(1.0, 99.9)
}

/// Normalised variable-zoom progression in `0.0..=1.0` (`0.0` widest, `1.0` tightest).
/// Returns `None` for fixed-zoom optics (e.g. FG42 scope).
#[must_use]
pub fn zoom_progress_fraction(weapon: Option<WeaponId>, zoom_fov_deg: f32) -> Option<f32> {
    let w = weapon?;
    if !matches!(
        w,
        WeaponId::GarandScope | WeaponId::K43Scope | WeaponId::Binoculars
    ) {
        return None;
    }
    let (out_fov, in_fov) = zoom_limits(w);
    let span = out_fov - in_fov;
    if span <= 1e-3 || !zoom_fov_deg.is_finite() || zoom_fov_deg <= 0.0 {
        return None;
    }
    Some(((out_fov - zoom_fov_deg) / span).clamp(0.0, 1.0))
}

/// Writes a Q3 view yaw as a binocular compass bearing string (e.g. `"NE 045°"`) into `out`.
pub fn write_compass_bearing(out: &mut String, yaw_deg: f32) {
    use std::fmt::Write as _;

    let heading = crate::ui::compass::heading_deg(yaw_deg);
    let deg = (heading.round() as i32).rem_euclid(360);
    let octant = (((heading + 22.5).rem_euclid(360.0) / 45.0).floor() as usize) % 8;
    const CARDINALS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    let _ = write!(out, "{} {:03}°", CARDINALS[octant], deg);
}

#[cfg(test)]
/// Formats a Q3 view yaw into a binocular compass bearing string (e.g. `"NE 045°"`).
#[must_use]
pub fn format_compass_bearing(yaw_deg: f32) -> String {
    let mut out = String::with_capacity(8);
    write_compass_bearing(&mut out, yaw_deg);
    out
}

fn srgba_to_linear_vec4(c: [f32; 4]) -> Vec4 {
    let lin = rgba(c).to_linear();
    Vec4::new(lin.red, lin.green, lin.blue, lin.alpha)
}

const fn scope_style_code(style: ScopeStyle) -> u32 {
    match style {
        ScopeStyle::Plain => 0,
        ScopeStyle::Cross => 1,
        ScopeStyle::Post => 2,
        ScopeStyle::Dot => 3,
    }
}

/// GPU parameters of [`ScopeReticleMaterial`] (mirrors `ScopeParams` in `scope_reticle.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct ScopeReticleUniform {
    /// `x` = viewport width (px), `y` = viewport height (px), `z` = line thickness (px),
    /// `w` = centre dot diameter (px).
    pub viewport_and_thickness: Vec4,
    /// `x` = aim spread (`0..=1`), `y` = zoom fraction (`0..=1`, or `-1` for fixed zoom),
    /// `z` = optical rim vignette strength (`0..=1`), `w` = unused.
    pub optics: Vec4,
    /// Linear RGBA of reticle lines / posts.
    pub reticle_color: Vec4,
    /// Linear RGBA of centre dot.
    pub dot_color: Vec4,
    /// `x` = mode (`0` scope / `1` binoc), `y` = style (`0..=3`), `z` = `SCOPE_FLAG_*`, `w` = `0`.
    pub mode_style_flags: UVec4,
}

impl ScopeReticleUniform {
    /// Builds the GPU uniform for a scoped rifle view.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn for_scope(
        style: ScopeStyle,
        w: f32,
        h: f32,
        line: f32,
        dot: f32,
        color: [f32; 4],
        dot_color: [f32; 4],
        aim_spread: f32,
        zoom_fraction: Option<f32>,
    ) -> Self {
        let mut flags = SCOPE_FLAG_SHOW_STADIA;
        let show_dot = match style {
            ScopeStyle::Cross | ScopeStyle::Dot => true,
            ScopeStyle::Post => dot_color != color,
            ScopeStyle::Plain => false,
        };
        if show_dot {
            flags |= SCOPE_FLAG_SHOW_DOT;
        }
        if zoom_fraction.is_some() {
            flags |= SCOPE_FLAG_SHOW_ZOOM_ARC;
        }
        Self {
            viewport_and_thickness: Vec4::new(w.max(1.0), h.max(1.0), line.max(1.0), dot.max(1.0)),
            optics: Vec4::new(
                aim_spread.clamp(0.0, 1.0),
                zoom_fraction.unwrap_or(-1.0),
                1.0,
                0.0,
            ),
            reticle_color: srgba_to_linear_vec4(color),
            dot_color: srgba_to_linear_vec4(dot_color),
            mode_style_flags: UVec4::new(SCOPE_MODE_SCOPE, scope_style_code(style), flags, 0),
        }
    }

    /// Builds the GPU uniform for a dual-lens binocular view.
    #[must_use]
    pub fn for_binoculars(w: f32, h: f32, zoom_fraction: Option<f32>) -> Self {
        let mut flags = SCOPE_FLAG_SHOW_STADIA;
        if zoom_fraction.is_some() {
            flags |= SCOPE_FLAG_SHOW_ZOOM_ARC;
        }
        Self {
            viewport_and_thickness: Vec4::new(w.max(1.0), h.max(1.0), 1.5, 2.0),
            optics: Vec4::new(0.0, zoom_fraction.unwrap_or(-1.0), 1.0, 0.0),
            reticle_color: srgba_to_linear_vec4([0.0, 0.0, 0.0, 0.92]),
            dot_color: Vec4::ZERO,
            mode_style_flags: UVec4::new(SCOPE_MODE_BINOC, 0, flags, 0),
        }
    }
}

/// `bevy_ui` material drawing crisp resolution-independent WWII sniper scope & binocular optics.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct ScopeReticleMaterial {
    /// Optical aperture, vignette, zoom arc and reticle SDF parameters.
    #[uniform(0)]
    pub params: ScopeReticleUniform,
}

impl UiMaterial for ScopeReticleMaterial {
    fn fragment_shader() -> ShaderRef {
        SCOPE_RETICLE_SHADER_HANDLE.into()
    }
}
