//! Custom `bevy_hanabi` modifiers (WGSL snippets) for ceiling-clipped rain streaks and
//! drifting snowflakes.

use std::borrow::Cow;

use bevy::prelude::*;
use bevy_hanabi::{
    Attribute, EvalContext, ExprError, ExprHandle, Modifier, ModifierContext, Module,
    RenderContext as HanabiRenderContext, RenderModifier, ShaderWriter,
};

use super::{SNOW_FALL_SPEED_RANGE, SNOW_FLAKE_SIZE_RANGE};

/// Texture slot name for the per-column [`SkyCeilingMap`] GPU heightfield bound on weather
/// emitters so precipitation clips cleanly at every roof and ground surface.
pub const WEATHER_CEILING_SLOT: &str = "etgold_weather_ceiling";

/// `bevy_hanabi` init modifier that distributes each newly spawned precipitation particle across
/// the full vertical sky-to-ground column above its `(x, z)` [`SkyCeilingMap`] roof/ground height.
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
/// against its own `(x, z)` column in [`SkyCeilingMap`].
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
    /// Vertex-shader WGSL fading rain streaks smoothly near the camera lens and out to ~960 units,
    /// modulating streak length by fall/wind velocity, and expanding sub-pixel quads to a
    /// resolution- and FOV-aware minimum footprint (`>= 2.8 px`) with energy-conserving coverage
    /// attenuation so slanted streaks stay continuous without MSAA.
    #[must_use]
    pub fn vertex_code() -> &'static str {
        "    // RainStreakRenderModifier (near/far fade, velocity stretch & screen-space AA)
    {
        let rain_dist = length(position - get_camera_position_effect_space());
        let rain_near = smoothstep(56.0, 160.0, rain_dist);
        let rain_far = 1.0 - smoothstep(560.0, 960.0, rain_dist);
        let rain_speed_scale = clamp(length(particle.velocity) / 860.0, 0.92, 1.14);
        size.x = size.x * rain_speed_scale;
        let rain_clip = transform_position_simulation_to_clip(position);
        let rain_depth = max(rain_clip.w, 1.0);
        let rain_px_scale = max(view.viewport.w * abs(view.clip_from_view[1][1]), 1.0);
        let rain_world_per_px = (2.0 * rain_depth) / rain_px_scale;
        let rain_phys_w = max(size.y, 1e-4);
        let rain_aa_w = max(rain_phys_w, rain_world_per_px * 2.8);
        let rain_coverage = clamp(rain_phys_w / rain_aa_w, 0.0, 1.0);
        let rain_aa_alpha = mix(rain_coverage, sqrt(rain_coverage), 0.25);
        size.y = rain_aa_w;
        color.a = color.a * rain_near * rain_far * rain_aa_alpha;
    }
"
    }

    /// Fragment-shader WGSL tapering streak width with a C1-smooth anti-aliased cross-section and
    /// length fade with a subdued sky-catch sheen.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // RainStreakRenderModifier (smooth AA streak cross-section & subtle droplet sheen)
    {
        let rain_across = max(0.0, 1.0 - abs(uv.y * 2.0 - 1.0));
        let rain_width = smoothstep(0.0, 1.0, rain_across);
        let rain_length = smoothstep(0.0, 0.65, uv.x) * (1.0 - smoothstep(0.86, 1.0, uv.x));
        let rain_core = rain_width * rain_width * smoothstep(0.48, 0.90, uv.x);
        let rain_alpha = color.a * rain_width * rain_length;
        if (rain_alpha < 0.005) {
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

impl Modifier for RainStreakRenderModifier {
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
        Cow::Borrowed(&[Attribute::POSITION, Attribute::VELOCITY])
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

impl RenderModifier for RainStreakRenderModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.vertex_code += Self::vertex_code();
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

/// `bevy_hanabi` init modifier giving every snowflake its own character: a size skewed towards
/// fine crystals, the matching still-air fall speed, a random flutter phase, the emitter's
/// current reset epoch and the ambient brightness.
///
/// Uses [`Attribute::F32_0`] (flutter phase, `0..1`), [`Attribute::F32_1`] (reset epoch) and
/// [`Attribute::F32_2`] (ambient brightness).
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SnowFlakeInitModifier {
    /// `Vec3` property expression for the prevailing wind velocity.
    pub wind: ExprHandle,
    /// `f32` property expression for the emitter's reset epoch.
    pub epoch: ExprHandle,
    /// `f32` property expression for the ambient flake brightness.
    pub light: ExprHandle,
}

impl SnowFlakeInitModifier {
    /// Generates the init-shader WGSL for one new flake.
    #[must_use]
    pub fn init_code(wind_expr: &str, epoch_expr: &str, light_expr: &str) -> String {
        let (size_min, size_max) = SNOW_FLAKE_SIZE_RANGE;
        let size_span = size_max - size_min;
        let (fall_min, fall_max) = SNOW_FALL_SPEED_RANGE;
        format!(
            "    // SnowFlakeInitModifier (per-flake size class, fall speed & flutter phase)
    {{
        let sfi_roll = frand();
        let sfi_class = sfi_roll * sfi_roll * sfi_roll;
        particle.size = {size_min:.2} + {size_span:.2} * sfi_class;
        particle.f32_0 = frand();
        particle.f32_1 = {epoch_expr};
        particle.f32_2 = {light_expr};
        let sfi_jitter = (frand3() - vec3<f32>(0.5)) * vec3<f32>(14.0, 6.0, 14.0);
        let sfi_fall = mix({fall_min:.1}, {fall_max:.1}, sfi_class);
        particle.velocity = {wind_expr} + sfi_jitter - vec3<f32>(0.0, sfi_fall, 0.0);
    }}
"
        )
    }
}

impl Modifier for SnowFlakeInitModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Init
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[
            Attribute::SIZE,
            Attribute::VELOCITY,
            Attribute::F32_0,
            Attribute::F32_1,
            Attribute::F32_2,
        ])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let wind_expr = context.eval(module, self.wind)?;
        let epoch_expr = context.eval(module, self.epoch)?;
        let light_expr = context.eval(module, self.light)?;
        context.main_code += &Self::init_code(&wind_expr, &epoch_expr, &light_expr);
        Ok(())
    }
}

/// `bevy_hanabi` update modifier moving snowflakes the way real ones fall: each flake relaxes
/// towards its own terminal fall speed carried by the wind, is pushed around by a slowly evolving
/// field of large eddies and smaller swirls (so neighbouring flakes move together), and flutters
/// from side to side at its own rhythm.
///
/// It also keeps the snowfall centred on the viewer without respawning it: a flake leaving the
/// square volume around `center` re-enters on the opposite side. Flakes below the volume, and
/// those from before the last emitter reset (teleport), are reaped.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SnowDriftModifier {
    /// `Vec3` property expression for the prevailing wind velocity.
    pub wind: ExprHandle,
    /// `Vec3` property expression for the centre of the snow volume.
    pub center: ExprHandle,
    /// `Vec3` property expression for the half-extents of the kill volume (only `y` is used).
    pub kill_half_size: ExprHandle,
    /// `f32` property expression for the horizontal half-extent of the wrap volume.
    pub half_extent: ExprHandle,
    /// `f32` property expression for the emitter's reset epoch.
    pub epoch: ExprHandle,
    /// `f32` property expression for the ambient flake brightness.
    pub light: ExprHandle,
}

impl SnowDriftModifier {
    /// Generates the update-shader WGSL; arguments are the evaluated property expressions in
    /// field order.
    #[must_use]
    pub fn update_code(
        wind_expr: &str,
        center_expr: &str,
        kill_half_size_expr: &str,
        half_extent_expr: &str,
        epoch_expr: &str,
        light_expr: &str,
    ) -> String {
        let (size_min, size_max) = SNOW_FLAKE_SIZE_RANGE;
        let inv_size_span = 1.0 / (size_max - size_min).max(1e-3);
        let (fall_min, fall_max) = SNOW_FALL_SPEED_RANGE;
        format!(
            "    // SnowDriftModifier (terminal fall, coherent eddies, flutter & viewer-volume wrap)
    {{
        let sd_center = {center_expr};
        let sd_floor_y = sd_center.y - {kill_half_size_expr}.y;
        if (particle.position.y < sd_floor_y || abs(particle.f32_1 - {epoch_expr}) > 0.5) {{
            is_alive = false;
        }} else {{
            let sd_time = sim_params.time;
            let sd_wind = {wind_expr};
            let sd_class = clamp((particle.size - {size_min:.2}) * {inv_size_span:.5}, 0.0, 1.0);
            // Stronger wind breaks into stronger turbulence.
            let sd_turb = 1.0 + clamp(length(sd_wind.xz) / 48.0, 0.0, 1.5);
            // Vectorized large eddies (~20 m) + faster swirls (~5 m) shared by nearby flakes.
            let sd_p = particle.position * 0.0058;
            let sd_eddy_a = sin(vec3<f32>(
                sd_p.z * 1.31 + sd_time * 0.29,
                sd_p.x * 1.7 + sd_p.z * 1.4 + sd_time * 0.33,
                sd_p.x * 1.19 - sd_time * 0.25 + 1.5707963,
            ));
            let sd_q = particle.position * 0.031;
            let sd_swirl = sin(vec3<f32>(
                sd_q.z + sd_q.y * 0.7 + sd_time * 0.9,
                sd_q.x * 0.8 - sd_q.z * 0.6 + sd_time * 0.7,
                sd_q.x - sd_q.y * 0.6 - sd_time * 0.8 + 1.5707963,
            )) * vec3<f32>(1.0, 0.5, 1.0);
            let sd_eddy = sd_eddy_a * vec3<f32>(1.0, 0.35, 1.0);
            // Each flake rocks from side to side at its own pace; big clumps swing wider and slower,
            // and every flake sinks a little faster through the middle of a swing.
            let sd_swing = particle.age * mix(2.6, 1.5, sd_class) + particle.f32_0 * 6.2831853;
            let sd_sc = vec2<f32>(sin(sd_swing), cos(sd_swing * 0.77 + particle.f32_0 * 11.0));
            let sd_flutter = vec3<f32>(sd_sc.x, 0.0, sd_sc.y) * mix(7.0, 13.0, sd_class);
            let sd_fall = mix({fall_min:.1}, {fall_max:.1}, sd_class)
                * (1.0 - 0.14 * (2.0 * sd_sc.x * sd_sc.y));
            let sd_target = sd_wind
                + sd_eddy * (9.0 * sd_turb)
                + sd_swirl * (4.0 * sd_turb)
                + sd_flutter
                - vec3<f32>(0.0, sd_fall, 0.0);
            // Flakes weigh almost nothing: rational 1/(1 + 3.5*dt) matches exp(-3.5*dt) for
            // normal frame steps without a transcendental exp() per flake.
            let sd_drag = 1.0 / (1.0 + 3.5 * max(sim_params.delta_time, 0.0));
            particle.velocity = mix(sd_target, particle.velocity, sd_drag);
            particle.f32_2 = {light_expr};

            let sd_half = max({half_extent_expr}, 32.0);
            let sd_rel = particle.position.xz - sd_center.xz;
            if (abs(sd_rel.x) > sd_half || abs(sd_rel.y) > sd_half) {{
                let sd_span = 2.0 * sd_half;
                let sd_wrapped = sd_rel - sd_span * floor((sd_rel + vec2<f32>(sd_half)) / sd_span);
                particle.position.x = sd_center.x + sd_wrapped.x;
                particle.position.z = sd_center.z + sd_wrapped.y;
            }}
        }}
    }}
"
        )
    }
}

impl Modifier for SnowDriftModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Update
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[
            Attribute::POSITION,
            Attribute::VELOCITY,
            Attribute::AGE,
            Attribute::SIZE,
            Attribute::F32_0,
            Attribute::F32_1,
            Attribute::F32_2,
        ])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        let wind_expr = context.eval(module, self.wind)?;
        let center_expr = context.eval(module, self.center)?;
        let kill_half_size_expr = context.eval(module, self.kill_half_size)?;
        let half_extent_expr = context.eval(module, self.half_extent)?;
        let epoch_expr = context.eval(module, self.epoch)?;
        let light_expr = context.eval(module, self.light)?;
        context.main_code += &Self::update_code(
            &wind_expr,
            &center_expr,
            &kill_half_size_expr,
            &half_extent_expr,
            &epoch_expr,
            &light_expr,
        );
        Ok(())
    }
}

/// `bevy_hanabi` render modifier drawing snowflakes as fine, soft-edged flecks the way a camera
/// sees them: slightly smeared along their motion, glinting as they tumble, kept small close to
/// the viewer and thinning to faint specks in the distance.
///
/// Reads the per-flake attributes written by [`SnowFlakeInitModifier`] / [`SnowDriftModifier`]
/// and replaces the billboard orientation set by a preceding [`OrientModifier`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Reflect)]
pub struct SnowFlakeRenderModifier;

impl SnowFlakeRenderModifier {
    /// Vertex-shader WGSL: distance / lifetime fades, tumbling glint, near-viewer size easing, a
    /// resolution-aware minimum footprint with matching coverage attenuation, and a short
    /// motion smear along the flake's on-screen velocity.
    #[must_use]
    pub fn vertex_code() -> &'static str {
        "    // SnowFlakeRenderModifier (fades, glint, size easing, screen-space AA & motion smear)
    {
        let snow_to = position - get_camera_position_effect_space();
        let snow_dist = max(length(snow_to), 1.0);
        let snow_view = snow_to / snow_dist;
        let snow_near = smoothstep(18.0, 60.0, snow_dist);
        // Fully faded before the edge of the viewer-centred volume, hiding the wrap-around.
        let snow_far = 1.0 - smoothstep(360.0, 530.0, snow_dist);
        let snow_life = smoothstep(0.0, 0.6, particle.age)
            * (1.0 - smoothstep(particle.lifetime - 2.0, particle.lifetime, particle.age));
        // Tumbling crystals catch and lose the light.
        let snow_glint = 0.84 + 0.16 * sin(
            particle.age * (2.1 + particle.f32_0 * 2.4) + particle.f32_0 * 19.0,
        );
        // Flakes are drawn larger than life so they still read at a distance; ease that
        // exaggeration off towards the viewer, where it would turn them into cotton balls.
        let snow_scale = mix(0.45, 1.0, smoothstep(30.0, 200.0, snow_dist));
        var snow_width = size.x * snow_scale;
        var snow_alpha = 1.0;
        // Never let a flake shrink below a couple of pixels; dim it by the lost coverage instead
        // so distant snow reads as a fine haze of specks rather than shimmering.
        let snow_clip = transform_position_simulation_to_clip(position);
        let snow_px_scale = max(view.viewport.w * abs(view.clip_from_view[1][1]), 1.0);
        let snow_world_per_px = (2.0 * max(snow_clip.w, 1.0)) / snow_px_scale;
        let snow_min_width = snow_world_per_px * 2.4;
        let snow_coverage = clamp(snow_width / snow_min_width, 0.0, 1.0);
        snow_alpha = snow_alpha * mix(snow_coverage * snow_coverage, snow_coverage, 0.35);
        snow_width = max(snow_width, snow_min_width);
        // Smear the flake along its on-screen motion over the exposure time.
        var snow_length = snow_width;
        let snow_slide = particle.velocity - snow_view * dot(particle.velocity, snow_view);
        let snow_speed = length(snow_slide);
        if (snow_speed > 1.0) {
            axis_x = snow_slide / snow_speed;
            axis_y = cross(snow_view, axis_x);
            axis_z = -snow_view;
            snow_length = snow_width + snow_speed * 0.011;
            snow_alpha = snow_alpha * snow_width / snow_length;
        }
        size = vec3<f32>(snow_length, snow_width, 1.0);
        color = vec4<f32>(
            vec3<f32>(0.90, 0.93, 0.98) * (particle.f32_2 * snow_glint),
            0.92 * snow_alpha * snow_near * snow_far * snow_life,
        );
    }
"
    }

    /// Fragment-shader WGSL shaping each flake as a soft clump: dense at the heart and feathered
    /// smoothly to nothing at the rim, with no hard disc edge.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // SnowFlakeRenderModifier (soft feathered flake profile)
    {
        let snow_q = uv * 2.0 - vec2<f32>(1.0);
        let snow_r2 = dot(snow_q, snow_q);
        if (snow_r2 >= 1.0) {
            discard;
        }
        let snow_body = (1.0 - snow_r2) * (1.0 - snow_r2);
        let snow_alpha = color.a * snow_body;
        if (snow_alpha < 0.004) {
            discard;
        }
        color = vec4<f32>(color.rgb, snow_alpha);
    }
"
    }
}

impl Modifier for SnowFlakeRenderModifier {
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
        Cow::Borrowed(&[
            Attribute::POSITION,
            Attribute::VELOCITY,
            Attribute::AGE,
            Attribute::LIFETIME,
            Attribute::SIZE,
            Attribute::F32_0,
            Attribute::F32_2,
        ])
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

impl RenderModifier for SnowFlakeRenderModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.vertex_code += Self::vertex_code();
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
