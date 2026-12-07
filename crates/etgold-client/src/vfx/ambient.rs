//! Camera-local biome-aware ambient micro-atmosphere particles (`r_expAmbientParticles`,
//! graduated into `ET Gold`, bypassed in `Classic` and `r_expDisabledMaps`).
//!
//! Automatically detects the active map's biome from existing map metadata (`WeatherConfig`,
//! `GlobalFogState`, `VisualLabRuntimeAssets`, `NightLighting`, and BSP shader names) and runs
//! lightweight GPU-simulated `bevy_hanabi` emitters:
//! - **Snow maps** (`Fuel Dump`, `Railgun`, ...): wind-driven ground spindrift skimming low across
//!   outdoor snow during gusts (`SkyCeilingMap`-clamped so it never spawns inside bunkers).
//! - **Desert / dry sunlit maps** (`Oasis`, ...): subtle low-altitude warm dust wisps and floating
//!   sunlit grit.
//! - **General sunlit maps**: delicate sunlit dust motes drifting slowly through the air.
//! - **Rainy / foggy / night maps** (`Radar`, `Battery`, `Gold Rush`, ...): ultra-subtle low-lying
//!   mist wisps hovering over damp outdoor ground and water.
//! - **Nearby fire / torch lights**: tiny slow-rising embers & ash near visible `MapPointLight`
//!   flames within range.
//!
//! Competitive clarity guardrails: all ambient layers fade completely out within ~72–165 units of
//! the camera lens, use subdued low opacity so enemy silhouettes and smoke screens remain crisp,
//! respect `cg_atmosphericEffects` and `r_particleQuality`, and despawn cleanly in `Classic`,
//! underwater, on map unload, or while menus/cinematics occlude the 3D world.

use std::borrow::Cow;
use std::sync::Arc;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, EffectMaterial, EffectProperties, EffectSpawner,
    EvalContext, ExprError, ExprHandle, ExprWriter, Gradient, LinearDragModifier, Modifier,
    ModifierContext, Module, OrientMode, OrientModifier, ParticleEffect,
    RenderContext as HanabiRenderContext, RenderModifier, SetAttributeModifier,
    SetPositionCircleModifier, ShaderWriter, ShapeDimension, SimulationSpace, SlotDimension,
    SpawnerSettings,
};
use etgold_bsp::BspMap;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::MapPointLight;
use crate::render::multiview::MultiviewCamera;
use crate::render::night::NightLighting;
use crate::render::occlusion::WorldViewOcclusion;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets,
};
use crate::ui::CvarStore;
use crate::vfx::particles::VfxQuality;
use crate::vfx::weather::{
    ATMOSPHERIC_EFFECTS_CVAR, WeatherConfig, WeatherKind, atmospheric_effects_scale,
    snow_flake_light,
};

/// Unique `bevy_hanabi` texture slot name for the ambient `SkyCeilingMap` heightfield.
/// Distinct from `WEATHER_CEILING_SLOT` so `bevy_hanabi`'s `(slot_name, dimension)` bind-group
/// cache never collides with precipitation emitters holding a separate texture handle.
pub const AMBIENT_CEILING_SLOT: &str = "etgold_ambient_ceiling";

/// Maximum concurrent fire/torch ember emitters active near the viewer.
const MAX_AMBIENT_EMBER_EMITTERS: usize = 2;

/// Maximum distance (Quake units) at which fire/torch lights spawn ambient rising embers.
const AMBIENT_EMBER_RANGE: f32 = 640.0;

/// GPU particle capacities (kept compact so ambient layers stay well under 0.1 ms).
const SPINDRIFT_CAPACITY: u32 = 256;
const DESERT_DUST_CAPACITY: u32 = 192;
const SUNLIT_MOTES_CAPACITY: u32 = 160;
const MIST_WISPS_CAPACITY: u32 = 96;
const FIRE_EMBERS_CAPACITY: u32 = 64;

/// Detected environmental biome for camera-local ambient micro-particles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AmbientBiome {
    #[default]
    None,
    /// Low wind-driven ground spindrift on snow maps.
    SnowSpindrift,
    /// Warm low sand/dust wisps and sunlit grit on desert maps.
    DesertDust,
    /// Delicate floating sunlit dust motes on bright outdoor/courtyard maps.
    SunlitMotes,
    /// Subtle low-lying damp mist wisps on rainy, foggy, or night maps.
    MistWisps,
}

impl AmbientBiome {
    /// Short UI-friendly name shown in Visual Lab diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::SnowSpindrift => "Snow spindrift",
            Self::DesertDust => "Desert dust & motes",
            Self::SunlitMotes => "Sunlit dust motes",
            Self::MistWisps => "Low mist wisps",
        }
    }
}

/// Identifies the role of an active [`AmbientParticleEmitter`] entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AmbientEmitterKind {
    Biome(AmbientBiome),
    FireEmbers(u8),
}

/// Marker component on GPU `bevy_hanabi` ambient micro-atmosphere emitters.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmbientParticleEmitter {
    pub kind: AmbientEmitterKind,
}

/// Pre-built `bevy_hanabi` [`EffectAsset`] handles for ambient biome layers.
#[derive(Resource, Clone)]
pub struct AmbientParticleAssets {
    pub spindrift: Handle<EffectAsset>,
    pub desert_dust: Handle<EffectAsset>,
    pub sunlit_motes: Handle<EffectAsset>,
    pub mist_wisps: Handle<EffectAsset>,
    pub fire_embers: Handle<EffectAsset>,
}

/// Live summary of ambient biome particle state (read by Visual Lab diagnostics).
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AmbientParticlesState {
    pub active_biome: AmbientBiome,
    pub is_desert_map: bool,
    pub active_ember_sources: usize,
}

/// Scans `bsp.shaders` for desert/sand material tokens so hot dry maps (*Oasis*, desert custom
/// maps) automatically receive warm dust wisps and subtle horizon shimmer.
#[must_use]
pub fn detect_desert_map(bsp: &BspMap) -> bool {
    const DESERT_TOKENS: &[&str] = &["sand", "desert", "oasis", "dune", "siwa", "egypt", "cairo"];
    const SNOW_TOKENS: &[&str] = &["snow", "ice", "glacier", "frost", "winter"];
    let mut desert_hits = 0usize;
    let mut snow_hits = 0usize;
    let total = bsp.shaders.len().max(1);
    for shader in &bsp.shaders {
        let lower = shader.name.to_ascii_lowercase();
        if DESERT_TOKENS.iter().any(|tok| lower.contains(tok)) {
            desert_hits += 1;
        }
        if SNOW_TOKENS.iter().any(|tok| lower.contains(tok)) {
            snow_hits += 1;
        }
    }
    desert_hits >= 3 && desert_hits > snow_hits && (desert_hits * 100 / total >= 4 || desert_hits >= 8)
}

/// Selects the active [`AmbientBiome`] from resolved map traits.
#[must_use]
pub fn select_ambient_biome(
    weather: WeatherKind,
    is_desert: bool,
    has_sun: bool,
    sun_is_moon: bool,
    has_fog: bool,
    night_factor: f32,
) -> AmbientBiome {
    match weather {
        WeatherKind::Snow => AmbientBiome::SnowSpindrift,
        WeatherKind::Rain => AmbientBiome::MistWisps,
        WeatherKind::None => {
            if sun_is_moon || (night_factor.is_finite() && night_factor >= 0.35) {
                AmbientBiome::MistWisps
            } else if is_desert && has_sun {
                AmbientBiome::DesertDust
            } else if has_fog {
                AmbientBiome::MistWisps
            } else {
                AmbientBiome::SunlitMotes
            }
        }
    }
}

/// `bevy_hanabi` init modifier placing newly spawned ambient particles within a height band above
/// the per-column [`SkyCeilingMap`] outdoor floor (`material_texture_{slot}`).
///
/// When `outdoor_only` is `true`, particles whose `(x, z)` column lies under a roof or indoor
/// volume (or outside the map bounds) are moved below the world floor and marked dead immediately
/// so snow spindrift and outdoor mist never appear inside bunkers.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
struct AmbientGroundBandInitModifier {
    slot: u32,
    ceiling_bounds: ExprHandle,
    band_min: f32,
    band_height: f32,
    outdoor_only: bool,
}

impl AmbientGroundBandInitModifier {
    #[must_use]
    fn init_code(&self, bounds_expr: &str) -> String {
        let slot = self.slot;
        let band_min = self.band_min;
        let band_height = self.band_height.max(1.0);
        let fallback_kill = if self.outdoor_only {
            "particle.position.y = -1.0e6;\n            particle.lifetime = 0.0;\n            particle.age = 1.0;"
        } else {
            "particle.position.y = (frand() * 2.0 - 1.0) * 110.0;"
        };
        format!(
            "    // AmbientGroundBandInitModifier (SkyCeilingMap ground-hugging band)
    {{
        let amb_origin = (transform * vec4<f32>(particle.position, 1.0)).xyz;
        let amb_bounds = {bounds_expr};
        var amb_placed = false;
        if (amb_bounds.z > 0.0 && amb_bounds.w > 0.0) {{
            let amb_uv = (amb_origin.xz - amb_bounds.xy) * amb_bounds.zw;
            if (amb_uv.x >= 0.0 && amb_uv.x <= 1.0 && amb_uv.y >= 0.0 && amb_uv.y <= 1.0) {{
                let amb_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
                let amb_coord = clamp(
                    vec2<i32>(floor(amb_uv * vec2<f32>(amb_dims))),
                    vec2<i32>(0),
                    amb_dims - vec2<i32>(1),
                );
                let amb_sample = textureLoad(material_texture_{slot}, amb_coord, 0);
                if (amb_sample.g > 0.5) {{
                    let amb_y = amb_sample.r + {band_min:.2} + frand() * {band_height:.2};
                    // Keep particles within reasonable vertical reach of the viewer.
                    if (abs(amb_y - amb_origin.y) <= 320.0) {{
                        particle.position.y = amb_y - transform[3].y;
                        amb_placed = true;
                    }}
                }}
            }}
        }}
        if (!amb_placed) {{
            {fallback_kill}
        }}
    }}
"
        )
    }
}

impl Modifier for AmbientGroundBandInitModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Init
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[Attribute::POSITION, Attribute::AGE, Attribute::LIFETIME])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let bounds_expr = context.eval(module, self.ceiling_bounds)?;
        context.main_code += &self.init_code(&bounds_expr);
        Ok(())
    }
}

/// `bevy_hanabi` render modifier shaping ambient motes, spindrift, mist wisps, and embers into
/// smooth Gaussian radial puffs with near-camera cutout, far atmospheric fade, and optional
/// subtle luminance twinkle.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
struct AmbientSoftMoteRenderModifier {
    near_fade_start: f32,
    near_fade_end: f32,
    far_fade_start: f32,
    far_fade_end: f32,
    twinkle: f32,
    stretch_x: f32,
}

impl AmbientSoftMoteRenderModifier {
    #[must_use]
    fn vertex_code(&self) -> String {
        let n0 = self.near_fade_start;
        let n1 = self.near_fade_end.max(n0 + 1.0);
        let f0 = self.far_fade_start;
        let f1 = self.far_fade_end.max(f0 + 1.0);
        let tw = self.twinkle.clamp(0.0, 0.6);
        let sx = self.stretch_x.max(0.5);
        format!(
            "    // AmbientSoftMoteRenderModifier (distance fade & optional stretch/twinkle)
    {{
        let amb_dist = length(position - get_camera_position_effect_space());
        let amb_near = smoothstep({n0:.1}, {n1:.1}, amb_dist);
        let amb_far = 1.0 - smoothstep({f0:.1}, {f1:.1}, amb_dist);
        let amb_tw = 1.0 - {tw:.3} + {tw:.3} * sin(particle.age * 4.7 + position.x * 0.13 + position.z * 0.17);
        size.x = size.x * {sx:.2};
        color.a = color.a * amb_near * amb_far * amb_tw;
    }}
"
        )
    }

    #[must_use]
    fn fragment_code() -> &'static str {
        "    // AmbientSoftMoteRenderModifier (soft Gaussian disc, zero hard edges)
    {
        let amb_d = (uv - vec2<f32>(0.5)) * 2.0;
        let amb_r2 = dot(amb_d, amb_d);
        if (amb_r2 >= 1.0) {
            discard;
        }
        let amb_edge = 1.0 - amb_r2;
        let amb_soft = amb_edge * amb_edge * exp(-amb_r2 * 1.4);
        let amb_alpha = color.a * amb_soft;
        if (amb_alpha < 0.003) {
            discard;
        }
        color.a = amb_alpha;
    }
"
    }
}

impl Modifier for AmbientSoftMoteRenderModifier {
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
        Cow::Borrowed(&[Attribute::POSITION, Attribute::AGE])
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

impl RenderModifier for AmbientSoftMoteRenderModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.vertex_code += &self.vertex_code();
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

fn attach_ambient_ceiling_slot(
    module: &mut Module,
    ceiling_bounds: ExprHandle,
    band_min: f32,
    band_height: f32,
    outdoor_only: bool,
) -> AmbientGroundBandInitModifier {
    module.add_texture_slot(AMBIENT_CEILING_SLOT, SlotDimension::D2);
    let slot = module
        .texture_layout()
        .get_slot_by_name(AMBIENT_CEILING_SLOT)
        .unwrap_or(0) as u32;
    AmbientGroundBandInitModifier {
        slot,
        ceiling_bounds,
        band_min,
        band_height,
        outdoor_only,
    }
}

/// Builds the GPU `bevy_hanabi` effect for low wind-driven snow spindrift.
#[must_use]
fn build_spindrift_effect() -> EffectAsset {
    let mut grad = Gradient::new();
    grad.add_key(0.0, Vec4::new(0.86, 0.91, 0.96, 0.0));
    grad.add_key(0.22, Vec4::new(0.86, 0.91, 0.96, 0.14));
    grad.add_key(0.75, Vec4::new(0.82, 0.88, 0.94, 0.11));
    grad.add_key(1.0, Vec4::new(0.80, 0.86, 0.92, 0.0));

    let writer = ExprWriter::new();
    let wind = writer.add_property("wind", Vec3::new(36.0, 0.0, 14.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());
    let light_tint = writer.add_property("light_tint", Vec4::ONE.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(440.0_f32).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-18.0, -4.0, -18.0))
            .uniform(writer.lit(Vec3::new(18.0, 14.0, 18.0)))
            + writer.prop(wind) * writer.lit(1.65))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        writer
            .lit(Vec2::new(26.0, 14.0))
            .uniform(writer.lit(Vec2::new(56.0, 26.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_life = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(1.8).uniform(writer.lit(3.4)).expr(),
    );
    let init_color = SetAttributeModifier::new(Attribute::HDR_COLOR, writer.prop(light_tint).expr());
    let drag = LinearDragModifier::new(writer.lit(0.25_f32).expr());
    let ceiling_expr = writer.prop(ceiling_bounds).expr();

    let mut module = writer.finish();
    let ground_band = attach_ambient_ceiling_slot(&mut module, ceiling_expr, 6.0, 42.0, true);

    EffectAsset::new(
        SPINDRIFT_CAPACITY,
        SpawnerSettings::rate(42.0.into()),
        module,
    )
    .with_name("et_ambient_snow_spindrift")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_age)
    .init(init_life)
    .init(ground_band)
    .init(init_vel)
    .init(init_size)
    .init(init_color)
    .update(drag)
    .render(ColorOverLifetimeModifier {
        gradient: grad,
        blend: ColorBlendMode::Modulate,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(AmbientSoftMoteRenderModifier {
        near_fade_start: 80.0,
        near_fade_end: 180.0,
        far_fade_start: 380.0,
        far_fade_end: 580.0,
        twinkle: 0.0,
        stretch_x: 1.85,
    })
}

/// Builds the GPU `bevy_hanabi` effect for warm low desert sand wisps and sunlit dust.
#[must_use]
fn build_desert_dust_effect() -> EffectAsset {
    let mut grad = Gradient::new();
    grad.add_key(0.0, Vec4::new(0.84, 0.72, 0.54, 0.0));
    grad.add_key(0.25, Vec4::new(0.84, 0.72, 0.54, 0.13));
    grad.add_key(0.78, Vec4::new(0.78, 0.66, 0.48, 0.10));
    grad.add_key(1.0, Vec4::new(0.75, 0.62, 0.44, 0.0));

    let writer = ExprWriter::new();
    let wind = writer.add_property("wind", Vec3::new(26.0, 0.0, 12.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());
    let light_tint = writer.add_property("light_tint", Vec4::ONE.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(460.0_f32).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-14.0, -3.0, -14.0))
            .uniform(writer.lit(Vec3::new(14.0, 12.0, 14.0)))
            + writer.prop(wind))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        writer
            .lit(Vec2::new(22.0, 14.0))
            .uniform(writer.lit(Vec2::new(52.0, 28.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_life = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(2.4).uniform(writer.lit(4.5)).expr(),
    );
    let init_color = SetAttributeModifier::new(Attribute::HDR_COLOR, writer.prop(light_tint).expr());
    let ceiling_expr = writer.prop(ceiling_bounds).expr();

    let mut module = writer.finish();
    let ground_band = attach_ambient_ceiling_slot(&mut module, ceiling_expr, 8.0, 56.0, true);

    EffectAsset::new(
        DESERT_DUST_CAPACITY,
        SpawnerSettings::rate(28.0.into()),
        module,
    )
    .with_name("et_ambient_desert_dust")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_age)
    .init(init_life)
    .init(ground_band)
    .init(init_vel)
    .init(init_size)
    .init(init_color)
    .render(ColorOverLifetimeModifier {
        gradient: grad,
        blend: ColorBlendMode::Modulate,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(AmbientSoftMoteRenderModifier {
        near_fade_start: 85.0,
        near_fade_end: 195.0,
        far_fade_start: 400.0,
        far_fade_end: 620.0,
        twinkle: 0.08,
        stretch_x: 1.65,
    })
}

/// Builds the GPU `bevy_hanabi` effect for delicate floating sunlit dust motes.
#[must_use]
fn build_sunlit_motes_effect() -> EffectAsset {
    let mut grad = Gradient::new();
    grad.add_key(0.0, Vec4::new(1.0, 0.94, 0.80, 0.0));
    grad.add_key(0.25, Vec4::new(1.0, 0.94, 0.80, 0.28));
    grad.add_key(0.75, Vec4::new(0.95, 0.89, 0.76, 0.22));
    grad.add_key(1.0, Vec4::new(0.90, 0.84, 0.72, 0.0));

    let writer = ExprWriter::new();
    let wind = writer.add_property("wind", Vec3::new(6.0, 0.0, 4.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());
    let light_tint = writer.add_property("light_tint", Vec4::ONE.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(340.0_f32).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-7.0, -2.5, -7.0))
            .uniform(writer.lit(Vec3::new(7.0, 5.5, 7.0)))
            + writer.prop(wind) * writer.lit(0.35))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        writer
            .lit(Vec2::splat(1.2))
            .uniform(writer.lit(Vec2::splat(2.8)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_life = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(3.0).uniform(writer.lit(5.8)).expr(),
    );
    let init_color = SetAttributeModifier::new(Attribute::HDR_COLOR, writer.prop(light_tint).expr());
    let ceiling_expr = writer.prop(ceiling_bounds).expr();

    let mut module = writer.finish();
    let ground_band = attach_ambient_ceiling_slot(&mut module, ceiling_expr, 14.0, 150.0, false);

    EffectAsset::new(
        SUNLIT_MOTES_CAPACITY,
        SpawnerSettings::rate(24.0.into()),
        module,
    )
    .with_name("et_ambient_sunlit_motes")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_age)
    .init(init_life)
    .init(ground_band)
    .init(init_vel)
    .init(init_size)
    .init(init_color)
    .render(ColorOverLifetimeModifier {
        gradient: grad,
        blend: ColorBlendMode::Modulate,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(AmbientSoftMoteRenderModifier {
        near_fade_start: 64.0,
        near_fade_end: 135.0,
        far_fade_start: 300.0,
        far_fade_end: 480.0,
        twinkle: 0.30,
        stretch_x: 1.0,
    })
}

/// Builds the GPU `bevy_hanabi` effect for ultra-subtle low-lying atmospheric mist wisps.
#[must_use]
fn build_mist_wisps_effect() -> EffectAsset {
    let mut grad = Gradient::new();
    grad.add_key(0.0, Vec4::new(0.76, 0.82, 0.88, 0.0));
    grad.add_key(0.28, Vec4::new(0.76, 0.82, 0.88, 0.075));
    grad.add_key(0.72, Vec4::new(0.72, 0.78, 0.85, 0.065));
    grad.add_key(1.0, Vec4::new(0.70, 0.76, 0.84, 0.0));

    let writer = ExprWriter::new();
    let wind = writer.add_property("wind", Vec3::new(14.0, 0.0, 8.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());
    let light_tint = writer.add_property("light_tint", Vec4::ONE.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(480.0_f32).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-8.0, -1.0, -8.0))
            .uniform(writer.lit(Vec3::new(8.0, 4.0, 8.0)))
            + writer.prop(wind) * writer.lit(0.65))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        writer
            .lit(Vec2::new(62.0, 32.0))
            .uniform(writer.lit(Vec2::new(112.0, 56.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_life = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(3.6).uniform(writer.lit(6.2)).expr(),
    );
    let init_color = SetAttributeModifier::new(Attribute::HDR_COLOR, writer.prop(light_tint).expr());
    let ceiling_expr = writer.prop(ceiling_bounds).expr();

    let mut module = writer.finish();
    let ground_band = attach_ambient_ceiling_slot(&mut module, ceiling_expr, 10.0, 44.0, true);

    EffectAsset::new(
        MIST_WISPS_CAPACITY,
        SpawnerSettings::rate(14.0.into()),
        module,
    )
    .with_name("et_ambient_mist_wisps")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_age)
    .init(init_life)
    .init(ground_band)
    .init(init_vel)
    .init(init_size)
    .init(init_color)
    .render(ColorOverLifetimeModifier {
        gradient: grad,
        blend: ColorBlendMode::Modulate,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(AmbientSoftMoteRenderModifier {
        near_fade_start: 110.0,
        near_fade_end: 240.0,
        far_fade_start: 420.0,
        far_fade_end: 660.0,
        twinkle: 0.0,
        stretch_x: 1.75,
    })
}

/// Builds the GPU `bevy_hanabi` effect for slow rising warm embers around active fire/torch lights.
#[must_use]
fn build_fire_embers_effect() -> EffectAsset {
    let mut grad = Gradient::new();
    grad.add_key(0.0, Vec4::new(1.8, 0.85, 0.25, 0.0));
    grad.add_key(0.15, Vec4::new(1.8, 0.78, 0.22, 0.90));
    grad.add_key(0.70, Vec4::new(1.1, 0.36, 0.08, 0.65));
    grad.add_key(1.0, Vec4::new(0.45, 0.12, 0.02, 0.0));

    let writer = ExprWriter::new();
    let wind = writer.add_property("wind", Vec3::ZERO.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(16.0_f32).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-12.0, 26.0, -12.0))
            .uniform(writer.lit(Vec3::new(12.0, 58.0, 12.0)))
            + writer.prop(wind) * writer.lit(0.35))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        writer
            .lit(Vec2::splat(1.1))
            .uniform(writer.lit(Vec2::splat(2.4)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_life = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(1.2).uniform(writer.lit(2.6)).expr(),
    );
    let accel = AccelModifier::new(writer.lit(Vec3::new(0.0, 8.0, 0.0)).expr());
    let drag = LinearDragModifier::new(writer.lit(0.55_f32).expr());

    EffectAsset::new(
        FIRE_EMBERS_CAPACITY,
        SpawnerSettings::rate(9.0.into()),
        writer.finish(),
    )
    .with_name("et_ambient_fire_embers")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Add)
    .init(init_pos)
    .init(init_vel)
    .init(init_size)
    .init(init_age)
    .init(init_life)
    .update(accel)
    .update(drag)
    .render(ColorOverLifetimeModifier {
        gradient: grad,
        blend: ColorBlendMode::Overwrite,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(AmbientSoftMoteRenderModifier {
        near_fade_start: 28.0,
        near_fade_end: 64.0,
        far_fade_start: 480.0,
        far_fade_end: 720.0,
        twinkle: 0.40,
        stretch_x: 1.0,
    })
}

/// Startup system registering all GPU `bevy_hanabi` [`AmbientParticleAssets`].
pub fn init_ambient_particle_assets(
    mut commands: Commands,
    mut effects: ResMut<Assets<EffectAsset>>,
) {
    commands.insert_resource(AmbientParticleAssets {
        spindrift: effects.add(build_spindrift_effect()),
        desert_dust: effects.add(build_desert_dust_effect()),
        sunlit_motes: effects.add(build_sunlit_motes_effect()),
        mist_wisps: effects.add(build_mist_wisps_effect()),
        fire_embers: effects.add(build_fire_embers_effect()),
    });
}

fn quality_rate_scale(quality: VfxQuality) -> f32 {
    match quality {
        VfxQuality::Classic => 0.0,
        VfxQuality::Enhanced => 0.72,
        VfxQuality::Ultra => 1.0,
    }
}

fn biome_base_rate(biome: AmbientBiome, gust_factor: f32) -> f32 {
    match biome {
        AmbientBiome::None => 0.0,
        AmbientBiome::SnowSpindrift => (28.0 + 34.0 * gust_factor.clamp(0.0, 1.5)).min(76.0),
        AmbientBiome::DesertDust => (20.0 + 18.0 * gust_factor.clamp(0.0, 1.5)).min(48.0),
        AmbientBiome::SunlitMotes => 20.0,
        AmbientBiome::MistWisps => 12.0,
    }
}

/// Cached desert-detection state so `bsp.shaders` is scanned at most once per loaded map.
#[derive(Default)]
pub struct AmbientBiomeCache {
    last_bsp_ptr: Option<usize>,
    is_desert: bool,
}

/// Read-only world, weather, and Visual Lab resources read by [`tick_ambient_particles_system`].
#[derive(SystemParam)]
pub struct AmbientParticleContext<'w> {
    assets: Option<Res<'w, AmbientParticleAssets>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    weather: Option<Res<'w, WeatherConfig>>,
    fog: Option<Res<'w, GlobalFogState>>,
    night: Option<Res<'w, NightLighting>>,
    vl_config: Option<Res<'w, VisualLabConfig>>,
    vl_cached: Option<Res<'w, CachedEffectiveVisualLab>>,
    vl_runtime: Option<Res<'w, VisualLabRuntimeAssets>>,
    settings: Option<Res<'w, RenderSettings>>,
    quality: Option<Res<'w, VfxQuality>>,
    cvars: Option<Res<'w, CvarStore>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
}

/// `Update`: synchronizes camera-local ambient biome particles and nearby fire embers with the
/// active map, weather gusts, `SkyCeilingMap`, and `r_expAmbientParticles` (`ET Gold` default;
/// bypassed in `Classic`, `r_expDisabledMaps`, underwater, or menu-occluded views).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_ambient_particles_system(
    mut commands: Commands,
    ctx: AmbientParticleContext<'_>,
    mut state: ResMut<AmbientParticlesState>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    fire_lights: Query<(&GlobalTransform, &MapPointLight)>,
    mut emitters: Query<(
        Entity,
        &AmbientParticleEmitter,
        &mut Transform,
        &mut EffectSpawner,
        &mut EffectProperties,
        Option<&mut EffectMaterial>,
    )>,
    mut cache: Local<AmbientBiomeCache>,
) {
    let Some(assets) = ctx.assets.as_deref() else {
        return;
    };
    let bsp = ctx.loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let bsp_ptr = ctx
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map(|b| Arc::as_ptr(b) as usize);
    if cache.last_bsp_ptr != bsp_ptr {
        cache.last_bsp_ptr = bsp_ptr;
        cache.is_desert = bsp.is_some_and(detect_desert_map);
    }
    state.is_desert_map = cache.is_desert;

    let enabled = ctx
        .vl_config
        .as_deref()
        .zip(ctx.settings.as_deref())
        .is_some_and(|(cfg, rs)| {
            let eff = ctx.loaded_map.as_deref().map_or_else(
                || cfg.effective(rs.preset, None),
                |lm| CachedEffectiveVisualLab::resolve(ctx.vl_cached.as_deref(), cfg, rs, lm),
            );
            eff.ambient_particles
        });
    let atmo_scale = ctx
        .cvars
        .as_deref()
        .and_then(|c| c.0.get_f32(ATMOSPHERIC_EFFECTS_CVAR))
        .map_or(1.0, atmospheric_effects_scale);
    let q_scale = ctx
        .quality
        .as_deref()
        .copied()
        .map_or(1.0, quality_rate_scale);
    let occluded = ctx
        .occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    let underwater = ctx.fog.as_deref().is_some_and(|f| f.underwater);
    let cam_pos = cameras.iter().next().map(GlobalTransform::translation);

    if !enabled
        || bsp.is_none()
        || atmo_scale <= 0.001
        || q_scale <= 0.001
        || occluded
        || underwater
        || cam_pos.is_none()
    {
        for (entity, ..) in &emitters {
            commands.entity(entity).try_despawn();
        }
        state.active_biome = AmbientBiome::None;
        state.active_ember_sources = 0;
        return;
    }

    let cam_pos = cam_pos.expect("checked above");
    let weather_kind = ctx.weather.as_deref().map_or(WeatherKind::None, |w| w.kind);
    let weather_wind = ctx
        .weather
        .as_deref()
        .map_or(Vec3::new(14.0, 0.0, 6.0), |w| w.wind);
    let has_sun = ctx.vl_runtime.as_deref().is_some_and(|r| r.has_sun);
    let sun_is_moon = ctx.vl_runtime.as_deref().is_some_and(|r| r.sun_is_moon);
    let has_fog = ctx.fog.as_deref().is_some_and(|f| f.map.is_some());
    let night_factor = ctx.night.as_deref().map_or(0.0, |n| n.night_factor);

    let biome = select_ambient_biome(
        weather_kind,
        cache.is_desert,
        has_sun,
        sun_is_moon,
        has_fog,
        night_factor,
    );
    state.active_biome = biome;

    // Ceiling GPU texture and bounds (shared with VisualLabRuntimeAssets; fallback to neutral).
    let ceiling_img = ctx
        .vl_runtime
        .as_deref()
        .and_then(|r| r.ceiling_texture.as_ref().or(r.neutral_fallback.as_ref()))
        .cloned();
    let ceiling_bounds = ctx
        .vl_runtime
        .as_deref()
        .filter(|r| r.ceiling_valid)
        .map_or(Vec4::ZERO, |r| r.ceiling_bounds);

    let gust_factor = (Vec2::new(weather_wind.x, weather_wind.z).length() / 70.0).clamp(0.0, 1.5);
    let rate = biome_base_rate(biome, gust_factor) * atmo_scale * q_scale;
    let light_gain = snow_flake_light(night_factor);
    let light_tint = Vec4::new(light_gain, light_gain, light_gain, 1.0);

    // Sync the single camera-following biome emitter.
    let desired_biome_kind = AmbientEmitterKind::Biome(biome);
    let mut biome_found = false;
    for (entity, marker, mut tf, mut spawner, props, mat) in &mut emitters {
        let AmbientEmitterKind::Biome(_) = marker.kind else {
            continue;
        };
        if marker.kind != desired_biome_kind {
            commands.entity(entity).try_despawn();
            continue;
        }
        biome_found = true;
        tf.translation = cam_pos;
        let next_settings = SpawnerSettings::rate(rate.max(0.1).into());
        if spawner.settings != next_settings {
            spawner.settings = next_settings;
        }
        spawner.active = rate > 0.05;
        let props = EffectProperties::set_if_changed(props, "wind", weather_wind.into());
        let props = EffectProperties::set_if_changed(props, "ceiling_bounds", ceiling_bounds.into());
        let _ = EffectProperties::set_if_changed(props, "light_tint", light_tint.into());
        if let (Some(img), Some(mut mat)) = (ceiling_img.as_ref(), mat)
            && mat.images.first() != Some(img)
        {
            mat.images = vec![img.clone()];
        }
    }

    if !biome_found
        && biome != AmbientBiome::None
        && let Some(ceiling_img) = ceiling_img
    {
        let effect = match biome {
            AmbientBiome::SnowSpindrift => assets.spindrift.clone(),
            AmbientBiome::DesertDust => assets.desert_dust.clone(),
            AmbientBiome::SunlitMotes => assets.sunlit_motes.clone(),
            AmbientBiome::MistWisps => assets.mist_wisps.clone(),
            AmbientBiome::None => unreachable!(),
        };
        let props = EffectProperties::default().with_properties([
            ("wind".to_owned(), weather_wind.into()),
            ("ceiling_bounds".to_owned(), ceiling_bounds.into()),
            ("light_tint".to_owned(), light_tint.into()),
        ]);
        commands.spawn((
            Name::new("AmbientBiomeParticles"),
            AmbientParticleEmitter {
                kind: desired_biome_kind,
            },
            ParticleEffect::new(effect),
            EffectSpawner::new(&SpawnerSettings::rate(rate.max(0.1).into())),
            EffectMaterial {
                images: vec![ceiling_img],
            },
            props,
            Transform::from_translation(cam_pos),
        ));
    }

    // Collect up to MAX_AMBIENT_EMBER_EMITTERS closest PVS-visible fire/torch lights in range.
    let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(bevy_to_et_pos(cam_pos)));
    let max_d2 = AMBIENT_EMBER_RANGE * AMBIENT_EMBER_RANGE;
    let mut nearest_fires: [(f32, Vec3); MAX_AMBIENT_EMBER_EMITTERS] =
        [(f32::INFINITY, Vec3::ZERO); MAX_AMBIENT_EMBER_EMITTERS];
    let mut fire_count = 0usize;
    for (tf, light) in &fire_lights {
        if !light.is_fire {
            continue;
        }
        let pos = tf.translation();
        if !pos.is_finite() {
            continue;
        }
        let d2 = pos.distance_squared(cam_pos);
        if d2 > max_d2 {
            continue;
        }
        if let Some(bsp) = bsp {
            let cluster = bsp.point_cluster(bevy_to_et_pos(pos));
            if !bsp.is_cluster_visible(cam_cluster, cluster) {
                continue;
            }
        }
        // Maintain sorted top-K closest fires.
        if fire_count < MAX_AMBIENT_EMBER_EMITTERS {
            nearest_fires[fire_count] = (d2, pos);
            fire_count += 1;
            nearest_fires[..fire_count].sort_by(|a, b| a.0.total_cmp(&b.0));
        } else if d2 < nearest_fires[MAX_AMBIENT_EMBER_EMITTERS - 1].0 {
            nearest_fires[MAX_AMBIENT_EMBER_EMITTERS - 1] = (d2, pos);
            nearest_fires.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
    }
    state.active_ember_sources = fire_count;

    let ember_rate = (8.5 * atmo_scale * q_scale).max(0.1);
    let mut seen_slot = [false; MAX_AMBIENT_EMBER_EMITTERS];
    for (entity, marker, mut tf, mut spawner, props, _) in &mut emitters {
        let AmbientEmitterKind::FireEmbers(slot) = marker.kind else {
            continue;
        };
        let idx = usize::from(slot);
        if idx >= fire_count {
            commands.entity(entity).try_despawn();
            continue;
        }
        seen_slot[idx] = true;
        tf.translation = nearest_fires[idx].1;
        let next_settings = SpawnerSettings::rate(ember_rate.into());
        if spawner.settings != next_settings {
            spawner.settings = next_settings;
        }
        spawner.active = true;
        let _ = EffectProperties::set_if_changed(props, "wind", weather_wind.into());
    }

    for (idx, seen) in seen_slot.iter().enumerate().take(fire_count) {
        if *seen {
            continue;
        }
        let props =
            EffectProperties::default().with_properties([("wind".to_owned(), weather_wind.into())]);
        commands.spawn((
            Name::new("AmbientFireEmbers"),
            AmbientParticleEmitter {
                kind: AmbientEmitterKind::FireEmbers(idx as u8),
            },
            ParticleEffect::new(assets.fire_embers.clone()),
            EffectSpawner::new(&SpawnerSettings::rate(ember_rate.into())),
            props,
            Transform::from_translation(nearest_fires[idx].1),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn biome_selection_covers_stock_et_map_archetypes() {
        // Fuel Dump / Railgun (snow weather)
        assert_eq!(
            select_ambient_biome(WeatherKind::Snow, false, true, false, true, 0.0),
            AmbientBiome::SnowSpindrift
        );
        // Radar (rain + fog)
        assert_eq!(
            select_ambient_biome(WeatherKind::Rain, false, true, false, true, 0.6),
            AmbientBiome::MistWisps
        );
        // Oasis (sunny desert)
        assert_eq!(
            select_ambient_biome(WeatherKind::None, true, true, false, false, 0.0),
            AmbientBiome::DesertDust
        );
        // Gold Rush (moonlit night)
        assert_eq!(
            select_ambient_biome(WeatherKind::None, false, true, true, false, 0.8),
            AmbientBiome::MistWisps
        );
        // Sunny daytime non-desert map
        assert_eq!(
            select_ambient_biome(WeatherKind::None, false, true, false, false, 0.0),
            AmbientBiome::SunlitMotes
        );
    }

    #[test]
    fn ambient_effects_build_valid_hanabi_assets() {
        for effect in [
            build_spindrift_effect(),
            build_desert_dust_effect(),
            build_sunlit_motes_effect(),
            build_mist_wisps_effect(),
            build_fire_embers_effect(),
        ] {
            assert!(effect.capacity() > 0);
        }
    }
}
