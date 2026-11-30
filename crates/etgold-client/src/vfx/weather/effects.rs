//! `bevy_hanabi` weather modifiers and GPU effect asset builders for rain, snow, and rain splashes.

use std::borrow::Cow;

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, EvalContext, ExprError, ExprHandle, ExprWriter,
    Gradient, KillAabbModifier, LinearDragModifier, Modifier, ModifierContext, Module, OrientMode,
    OrientModifier, SetAttributeModifier, SetPositionCircleModifier, ShaderWriter, ShapeDimension,
    SimulationSpace, SizeOverLifetimeModifier, SlotDimension, SpawnerSettings,
};

use super::{
    DEFAULT_RAIN_SPAWN_RADIUS, DEFAULT_SNOW_SPAWN_RADIUS, RAIN_EFFECT_CAPACITY,
    RAIN_STREAK_LENGTH_RANGE, RAIN_STREAK_WIDTH_RANGE, SNOW_EFFECT_CAPACITY, SNOW_FLAKE_SIZE_RANGE,
    WeatherKind,
};
use crate::vfx::particles::VfxQuality;

/// Texture slot name for the per-column [`super::SkyCeilingMap`] GPU heightfield bound on weather
/// emitters so precipitation clips cleanly at every roof and ground surface.
pub const WEATHER_CEILING_SLOT: &str = "etgold_weather_ceiling";

/// `bevy_hanabi` init modifier that distributes each newly spawned precipitation particle across
/// the full vertical sky-to-ground column above its `(x, z)` [`super::SkyCeilingMap`] roof/ground
/// height.
///
/// Spawning across `[max(min_y, ceiling_y + margin), emitter_y]` populates foreground, midground,
/// and sky immediately on map load and during fast camera motion without ever spawning beneath
/// roofs or bunkers.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct WeatherColumnInitModifier {
    /// Index of the [`WEATHER_CEILING_SLOT`] texture slot in the effect module.
    pub slot: u32,
    /// `Vec4` property expression `(origin_x, origin_z, inv_world_width, inv_world_depth)`.
    pub ceiling_bounds: ExprHandle,
    /// `f32` property expression for the vertical column height (`emitter_pos.y - min_y`).
    pub column_height: ExprHandle,
    /// Vertical clearance above the column's roof/ground height (Quake units).
    pub margin: f32,
}

impl WeatherColumnInitModifier {
    /// Generates init-shader WGSL distributing `particle.position.y` over the open column above
    /// `material_texture_{slot}`.
    #[must_use]
    pub fn init_code(&self, bounds_expr: &str, column_height_expr: &str) -> String {
        let slot = self.slot;
        let margin = self.margin.max(0.0);
        format!(
            "    // WeatherColumnInitModifier (sky-to-ground column spawn clipped by SkyCeilingMap)
    {{
        let wci_top = (transform * vec4<f32>(particle.position, 1.0)).xyz;
        let wci_bounds = {bounds_expr};
        var wci_floor_y = wci_top.y - max({column_height_expr}, 32.0);
        if (wci_bounds.z > 0.0 && wci_bounds.w > 0.0) {{
            let wci_uv = (wci_top.xz - wci_bounds.xy) * wci_bounds.zw;
            if (wci_uv.x >= 0.0 && wci_uv.x <= 1.0 && wci_uv.y >= 0.0 && wci_uv.y <= 1.0) {{
                let wci_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
                let wci_coord = clamp(
                    vec2<i32>(floor(wci_uv * vec2<f32>(wci_dims))),
                    vec2<i32>(0),
                    wci_dims - vec2<i32>(1),
                );
                let wci_sample = textureLoad(material_texture_{slot}, wci_coord, 0);
                if (wci_sample.g > 0.5) {{
                    wci_floor_y = max(wci_floor_y, wci_sample.r + {margin:.2});
                }}
            }}
        }}
        let wci_span = max(wci_top.y - wci_floor_y, 0.0);
        particle.position.y = particle.position.y - frand() * wci_span;
    }}
"
        )
    }
}

impl Modifier for WeatherColumnInitModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Init
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[Attribute::POSITION])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let bounds_expr = context.eval(module, self.ceiling_bounds)?;
        let column_height_expr = context.eval(module, self.column_height)?;
        context.main_code += &self.init_code(&bounds_expr, &column_height_expr);
        Ok(())
    }
}

/// `bevy_hanabi` update modifier that kills each precipitation particle in the compute shader
/// against its own `(x, z)` column in [`super::SkyCeilingMap`].
///
/// Unlike a single flat [`KillAabbModifier`] bottom plane (which either lets rain fall through
/// roofs when outdoors or erases all outdoor rain as soon as the viewer steps indoors), per-column
/// GPU lookup keeps outdoor rain visible through doorways and windows while immediately reaping
/// and recycling any drop that spawns beneath or reaches a roof or ground surface.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct WeatherCeilingClipModifier {
    /// Index of the [`WEATHER_CEILING_SLOT`] texture slot in the effect module.
    pub slot: u32,
    /// `Vec4` property expression `(origin_x, origin_z, inv_world_width, inv_world_depth)`.
    pub ceiling_bounds: ExprHandle,
    /// Vertical clearance above the ceiling/ground height (Quake units) so the lower half of an
    /// elongated rain streak does not poke through a thin roof.
    pub margin: f32,
}

impl WeatherCeilingClipModifier {
    /// Generates update-shader WGSL killing particles at or below `material_texture_{slot}`.
    #[must_use]
    pub fn update_code(&self, bounds_expr: &str) -> String {
        let slot = self.slot;
        let margin = self.margin.max(0.0);
        format!(
            "    // WeatherCeilingClipModifier (per-column SkyCeilingMap compute kill)
    {{
        let wc_bounds = {bounds_expr};
        if (wc_bounds.z > 0.0 && wc_bounds.w > 0.0) {{
            let wc_next = particle.position + particle.velocity * sim_params.delta_time;
            let wc_uv = (wc_next.xz - wc_bounds.xy) * wc_bounds.zw;
            if (wc_uv.x >= 0.0 && wc_uv.x <= 1.0 && wc_uv.y >= 0.0 && wc_uv.y <= 1.0) {{
                let wc_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
                let wc_coord = clamp(
                    vec2<i32>(floor(wc_uv * vec2<f32>(wc_dims))),
                    vec2<i32>(0),
                    wc_dims - vec2<i32>(1),
                );
                let wc_sample = textureLoad(material_texture_{slot}, wc_coord, 0);
                if (wc_sample.g > 0.5 && min(particle.position.y, wc_next.y) <= wc_sample.r + {margin:.2}) {{
                    is_alive = false;
                }}
            }}
        }}
    }}
"
        )
    }
}

impl Modifier for WeatherCeilingClipModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Update
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[Attribute::POSITION, Attribute::VELOCITY])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let bounds_expr = context.eval(module, self.ceiling_bounds)?;
        context.main_code += &self.update_code(&bounds_expr);
        Ok(())
    }
}

/// `bevy_hanabi` render modifier shaping raindrop billboards into slender, feathered, motion-blurred
/// rain streaks with smooth near-camera and far-distance atmospheric attenuation.
#[derive(Debug, Clone, Copy, PartialEq, Default, Reflect)]
pub struct RainStreakRenderModifier;

impl RainStreakRenderModifier {
    /// Vertex-shader WGSL fading rain streaks smoothly near the camera lens and out to ~960 units
    /// while modulating streak length by fall/wind velocity and preventing sub-pixel far aliasing.
    #[must_use]
    pub fn vertex_code() -> &'static str {
        "    // RainStreakRenderModifier (near/far camera distance attenuation & velocity stretch)
    {
        let rain_dist = length(position - get_camera_position_effect_space());
        let rain_near = smoothstep(56.0, 160.0, rain_dist);
        let rain_far = 1.0 - smoothstep(560.0, 960.0, rain_dist);
        let rain_speed_scale = clamp(length(particle.velocity) / 860.0, 0.92, 1.14);
        size.x = size.x * rain_speed_scale;
        size.y = max(size.y, rain_dist * 0.00048);
        color.a = color.a * rain_near * rain_far;
    }
"
    }

    /// Fragment-shader WGSL tapering streak width and length into a razor-fine atmospheric streak
    /// with a subdued sky-catch sheen.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // RainStreakRenderModifier (tapered streak cross-section & subtle droplet sheen)
    {
        let rain_across = max(0.0, 1.0 - abs(uv.y * 2.0 - 1.0));
        let rain_width = rain_across * (0.45 + 0.55 * rain_across);
        let rain_length = smoothstep(0.0, 0.65, uv.x) * (1.0 - smoothstep(0.86, 1.0, uv.x));
        let rain_core = rain_width * rain_width * smoothstep(0.48, 0.90, uv.x);
        let rain_alpha = color.a * rain_width * rain_length;
        if (rain_alpha < 0.002) {
            discard;
        }
        color = vec4<f32>(
            color.rgb + vec3<f32>(0.02, 0.025, 0.03) * rain_core,
            rain_alpha,
        );
    }
"
    }
}

impl_hanabi_render_modifier!(
    RainStreakRenderModifier,
    attributes: &[Attribute::POSITION, Attribute::VELOCITY],
    apply_render: |_this, ctx| {
        ctx.set_needs_uv();
        ctx.vertex_code += Self::vertex_code();
        ctx.fragment_code += Self::fragment_code();
    }
);

/// `bevy_hanabi` render modifier giving snowflakes a crisp bright-core radial profile with smooth
/// near/far fade and mild distance size compensation so flakes read cleanly against overcast skies.
#[derive(Debug, Clone, Copy, PartialEq, Default, Reflect)]
pub struct SnowFlakeRenderModifier;

impl SnowFlakeRenderModifier {
    /// Vertex-shader WGSL applying near/far distance fade and mild distance size compensation.
    #[must_use]
    pub fn vertex_code() -> &'static str {
        "    // SnowFlakeRenderModifier (near/far fade & mild distance size compensation)
    {
        let snow_dist = length(position - get_camera_position_effect_space());
        let snow_near = smoothstep(24.0, 68.0, snow_dist);
        let snow_far = 1.0 - smoothstep(540.0, 780.0, snow_dist);
        let snow_dist_scale = 1.0 + clamp((snow_dist - 160.0) / 520.0, 0.0, 1.0) * 0.45;
        size = size * snow_dist_scale;
        color.a = color.a * snow_near * snow_far;
    }
"
    }

    /// Fragment-shader WGSL shaping each snowflake with a crisp bright-white crystal core and a
    /// soft anti-aliased halo instead of a diffuse grey smoke puff.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // SnowFlakeRenderModifier (crisp bright-core snowflake radial profile)
    {
        let snow_d = length(uv * 2.0 - vec2<f32>(1.0));
        if (snow_d >= 1.0) {
            discard;
        }
        let snow_core = 1.0 - smoothstep(0.22, 0.62, snow_d);
        let snow_halo = 1.0 - smoothstep(0.45, 0.98, snow_d);
        let snow_alpha = color.a * clamp(snow_core * 0.80 + snow_halo * 0.30, 0.0, 1.0);
        if (snow_alpha < 0.008) {
            discard;
        }
        let snow_rgb = mix(color.rgb, vec3<f32>(1.28, 1.32, 1.38), snow_core * 0.75);
        color = vec4<f32>(snow_rgb, snow_alpha);
    }
"
    }
}

impl_hanabi_render_modifier!(
    SnowFlakeRenderModifier,
    attributes: &[Attribute::POSITION],
    apply_render: |_this, ctx| {
        ctx.set_needs_uv();
        ctx.vertex_code += Self::vertex_code();
        ctx.fragment_code += Self::fragment_code();
    }
);

/// Computes the GPU precipitation spawn rate (particles / second) for `(kind, quality, intensity)`.
#[must_use]
pub fn weather_spawn_rate(kind: WeatherKind, quality: VfxQuality, intensity: f32) -> f32 {
    let budget = (quality.weather_particle_budget() as f32) * intensity.clamp(0.0, 2.0);
    if budget <= 0.0 {
        return 0.0;
    }
    match kind {
        WeatherKind::None => 0.0,
        WeatherKind::Rain => (budget / 0.90).clamp(1.0, 2800.0),
        WeatherKind::Snow => (budget / 5.5).clamp(1.0, 720.0),
    }
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for per-column ceiling-clipped rain streaks.
#[must_use]
pub fn build_rain_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.56, 0.63, 0.70, 0.0));
    color_gradient.add_key(0.08, Vec4::new(0.56, 0.63, 0.70, 0.115));
    color_gradient.add_key(0.86, Vec4::new(0.52, 0.59, 0.66, 0.095));
    color_gradient.add_key(1.0, Vec4::new(0.52, 0.59, 0.66, 0.0));

    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", DEFAULT_RAIN_SPAWN_RADIUS.into());
    let spawn_column_height = writer.add_property("spawn_column_height", 480.0_f32.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let streak_scale = writer.add_property("streak_scale", Vec2::ONE.into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(1024.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.prop(spawn_radius).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-24.0, -980.0, -24.0))
            .uniform(writer.lit(Vec3::new(24.0, -740.0, 24.0)))
            + writer.prop(wind) * writer.lit(2.2))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        (writer
            .lit(Vec2::new(
                RAIN_STREAK_LENGTH_RANGE.0,
                RAIN_STREAK_WIDTH_RANGE.0,
            ))
            .uniform(writer.lit(Vec2::new(
                RAIN_STREAK_LENGTH_RANGE.1,
                RAIN_STREAK_WIDTH_RANGE.1,
            )))
            * writer.prop(streak_scale))
        .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.55).uniform(writer.lit(0.90)).expr(),
    );
    let kill_aabb = KillAabbModifier::new(
        writer.prop(kill_center).expr(),
        writer.prop(kill_half_size).expr(),
    );
    let ceiling_bounds_expr = writer.prop(ceiling_bounds).expr();
    let spawn_column_height_expr = writer.prop(spawn_column_height).expr();

    let mut module = writer.finish();
    module.add_texture_slot(WEATHER_CEILING_SLOT, SlotDimension::D2);
    let ceiling_slot = module
        .texture_layout()
        .get_slot_by_name(WEATHER_CEILING_SLOT)
        .unwrap_or(0) as u32;
    let init_column = WeatherColumnInitModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        column_height: spawn_column_height_expr,
        margin: 48.0,
    };
    let ceiling_clip = WeatherCeilingClipModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        margin: 48.0,
    };

    EffectAsset::new(
        RAIN_EFFECT_CAPACITY,
        SpawnerSettings::rate(900.0.into()),
        module,
    )
    .with_name("et_weather_rain")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_column)
    .init(init_vel)
    .init(init_size)
    .init(init_age)
    .init(init_lifetime)
    .update(kill_aabb)
    .update(ceiling_clip)
    .render(ColorOverLifetimeModifier {
        gradient: color_gradient,
        blend: ColorBlendMode::Overwrite,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::AlongVelocity))
    .render(RainStreakRenderModifier)
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for per-column ceiling-clipped drifting snow.
#[must_use]
pub fn build_snow_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.96, 0.98, 1.0, 0.0));
    color_gradient.add_key(0.04, Vec4::new(0.98, 0.99, 1.0, 0.94));
    color_gradient.add_key(0.86, Vec4::new(0.94, 0.97, 1.0, 0.88));
    color_gradient.add_key(1.0, Vec4::new(0.94, 0.97, 1.0, 0.0));

    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", DEFAULT_SNOW_SPAWN_RADIUS.into());
    let spawn_column_height = writer.add_property("spawn_column_height", 480.0_f32.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(768.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.prop(spawn_radius).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-14.0, -62.0, -14.0))
            .uniform(writer.lit(Vec3::new(14.0, -42.0, 14.0)))
            + writer.prop(wind))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE,
        writer
            .lit(SNOW_FLAKE_SIZE_RANGE.0)
            .uniform(writer.lit(SNOW_FLAKE_SIZE_RANGE.1))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(4.2).uniform(writer.lit(6.8)).expr(),
    );
    let update_drag = LinearDragModifier::new(writer.lit(0.25).expr());
    let update_wind = AccelModifier::new(
        (writer.prop(wind) * writer.lit(0.25) + writer.lit(Vec3::new(0.0, -12.0, 0.0))).expr(),
    );
    let kill_aabb = KillAabbModifier::new(
        writer.prop(kill_center).expr(),
        writer.prop(kill_half_size).expr(),
    );
    let ceiling_bounds_expr = writer.prop(ceiling_bounds).expr();
    let spawn_column_height_expr = writer.prop(spawn_column_height).expr();

    let mut module = writer.finish();
    module.add_texture_slot(WEATHER_CEILING_SLOT, SlotDimension::D2);
    let ceiling_slot = module
        .texture_layout()
        .get_slot_by_name(WEATHER_CEILING_SLOT)
        .unwrap_or(0) as u32;
    let init_column = WeatherColumnInitModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        column_height: spawn_column_height_expr,
        margin: 2.0,
    };
    let ceiling_clip = WeatherCeilingClipModifier {
        slot: ceiling_slot,
        ceiling_bounds: ceiling_bounds_expr,
        margin: 2.0,
    };

    EffectAsset::new(
        SNOW_EFFECT_CAPACITY,
        SpawnerSettings::rate(180.0.into()),
        module,
    )
    .with_name("et_weather_snow")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_column)
    .init(init_vel)
    .init(init_size)
    .init(init_age)
    .init(init_lifetime)
    .update(update_drag)
    .update(update_wind)
    .update(kill_aabb)
    .update(ceiling_clip)
    .render(ColorOverLifetimeModifier {
        gradient: color_gradient,
        blend: ColorBlendMode::Overwrite,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(SnowFlakeRenderModifier)
}

/// Builds the one-shot droplet crown of a raindrop striking a surface.
#[must_use]
pub fn build_rain_splash_effect() -> EffectAsset {
    let mut colors = Gradient::new();
    colors.add_key(0.0, Vec4::new(0.56, 0.63, 0.70, 0.28));
    colors.add_key(1.0, Vec4::new(0.56, 0.63, 0.70, 0.0));
    let mut sizes = Gradient::new();
    sizes.add_key(0.0, Vec3::new(0.9, 0.9, 1.0));
    sizes.add_key(1.0, Vec3::new(0.45, 0.45, 1.0));
    let writer = ExprWriter::new();
    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(1.5).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-20.0, 26.0, -20.0))
            .uniform(writer.lit(Vec3::new(20.0, 52.0, 20.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.18).uniform(writer.lit(0.3)).expr(),
    );
    let gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -520.0, 0.0)).expr());
    EffectAsset::new(16, SpawnerSettings::once(5.0.into()), writer.finish())
        .with_name("et_weather_rain_splash")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(gravity)
        .render(ColorOverLifetimeModifier {
            gradient: colors,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: sizes,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(crate::vfx::soft_particles::SoftPuffModifier::SOFT)
}
