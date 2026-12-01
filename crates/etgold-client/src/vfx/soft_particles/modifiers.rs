//! `bevy_hanabi` render modifiers for soft billboards: the scene-depth fade (`#200`), the
//! feathered `smokePuff` falloff and the sprite alpha cutout.

use std::borrow::Cow;

use bevy::prelude::*;
use bevy_hanabi::{
    Attribute, EvalContext, ExprError, Modifier, ModifierContext, Module,
    RenderContext as HanabiRenderContext, RenderModifier, ShaderWriter,
};

use super::SOFT_DEPTH_SCALE;

/// CPU mirror of the fragment fade: `scene_minus_particle` = distance from the billboard
/// fragment to the scene surface behind it (Quake units).
#[cfg(test)]
#[must_use]
pub fn soft_depth_fade(scene_minus_particle: f32, fade_distance: f32, min_fade: f32) -> f32 {
    let x = (scene_minus_particle / fade_distance.max(1e-3)).clamp(0.0, 1.0);
    let s = x * x * (3.0 - 2.0 * x);
    min_fade + (1.0 - min_fade) * s
}

/// `bevy_hanabi` render modifier fading billboard fragments against the scene depth copy.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SoftDepthFadeModifier {
    /// Index of the [`super::SOFT_DEPTH_SLOT`] texture slot in the effect module.
    pub slot: u32,
    /// Fade distance in world units.
    pub fade_distance: f32,
    /// Minimum kept opacity fraction (`0` = full fade at contact).
    pub min_fade: f32,
    /// Additive effects fade their colour instead of their alpha.
    pub additive: bool,
}

impl SoftDepthFadeModifier {
    /// WGSL fragment code of the modifier.
    #[must_use]
    pub fn fragment_code(&self) -> String {
        let slot = self.slot;
        let fade = self.fade_distance.max(1e-3);
        let min_fade = self.min_fade.clamp(0.0, 1.0);
        let apply = if self.additive {
            "color = vec4<f32>(color.rgb * sd_fade, color.a * sd_fade);"
        } else {
            "color.a = color.a * sd_fade;"
        };
        format!(
            "    // SoftDepthFadeModifier (etgold #200)
    {{
        let sd_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
        let sd_uv = clamp(
            (in.position.xy - view.viewport.xy) / max(view.viewport.zw, vec2<f32>(1.0)),
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        let sd_coord = clamp(
            vec2<i32>(sd_uv * vec2<f32>(sd_dims)),
            vec2<i32>(0),
            max(sd_dims - vec2<i32>(1), vec2<i32>(0)),
        );
        let sd_scene = textureLoad(material_texture_{slot}, sd_coord, 0).r / {SOFT_DEPTH_SCALE:.1};
        let sd_near = view.clip_from_view[3][2];
        let sd_particle_z = sd_near / max(in.position.z, 1e-9);
        let sd_scene_z = sd_near / max(sd_scene, 1e-9);
        let sd_x = clamp((sd_scene_z - sd_particle_z) / {fade:.4}, 0.0, 1.0);
        let sd_fade = mix({min_fade:.4}, 1.0, sd_x * sd_x * (3.0 - 2.0 * sd_x));
        {apply}
        if (color.a < 0.004) {{
            discard;
        }}
    }}
"
        )
    }
}

impl Modifier for SoftDepthFadeModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for SoftDepthFadeModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.fragment_code += &self.fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

/// CPU mirror of [`SoftPuffModifier`]: opacity factor of a puff billboard at normalized radius
/// `d` (`0` = centre, `1` = edge), solid inside `inner` and smoothly falling to `0` at the edge.
#[cfg(test)]
#[must_use]
pub fn soft_puff_alpha(d: f32, inner: f32) -> f32 {
    let inner = inner.clamp(0.0, 0.99);
    let x = ((d - inner) / (1.0 - inner)).clamp(0.0, 1.0);
    1.0 - x * x * (3.0 - 2.0 * x)
}

/// `bevy_hanabi` render modifier giving round smoke / dust billboards a soft radial falloff
/// (ET's blurry `smokePuff` sprite) instead of [`RoundModifier`]'s hard-edged discard disc,
/// which stacks into flat, cut-out circles.
///
/// [`RoundModifier`]: bevy_hanabi::RoundModifier
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SoftPuffModifier {
    /// Normalized radius inside which the puff keeps full opacity.
    pub inner: f32,
    /// Additive effects fade their colour instead of their alpha.
    pub additive: bool,
}

impl SoftPuffModifier {
    /// Soft smoke puff (most of the sprite feathers out).
    pub const SOFT: Self = Self {
        inner: 0.3,
        additive: false,
    };

    /// WGSL fragment code of the modifier.
    #[must_use]
    pub fn fragment_code(&self) -> String {
        let inner = self.inner.clamp(0.0, 0.99);
        let apply = if self.additive {
            "color = vec4<f32>(color.rgb * sp_fade, color.a * sp_fade);"
        } else {
            "color.a = color.a * sp_fade;"
        };
        format!(
            "    // SoftPuffModifier (etgold #268)
    {{
        let sp_d = length(in.uv * 2.0 - vec2<f32>(1.0));
        if (sp_d >= 1.0) {{
            discard;
        }}
        let sp_x = clamp((sp_d - {inner:.4}) / {span:.4}, 0.0, 1.0);
        let sp_fade = 1.0 - sp_x * sp_x * (3.0 - 2.0 * sp_x);
        {apply}
        if (color.a < 0.004) {{
            discard;
        }}
    }}
",
            span = 1.0 - inner,
        )
    }
}

impl Modifier for SoftPuffModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for SoftPuffModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.fragment_code += &self.fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

/// `bevy_hanabi` render modifier discarding transparent sprite fragments (`color.a < 0.004`)
/// after sprite texture modulation to cut overdraw on large smoke and explosion billboards (#371).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Reflect)]
pub struct AlphaDiscardModifier;

impl AlphaDiscardModifier {
    /// WGSL fragment code discarding near-zero alpha fragments.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // AlphaDiscardModifier (etgold #371)
    if (color.a < 0.004) {
        discard;
    }
"
    }
}

impl Modifier for AlphaDiscardModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for AlphaDiscardModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.fragment_code += Self::fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}
