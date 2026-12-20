//! Visual Lab per-emitter particle lighting (`#307`, `r_expParticleLighting`).
//!
//! Modulates GPU smoke, dust, debris, and explosion-smoke RGB (never alpha) from:
//! 1. Local BSP volumetric lightgrid ambient + directed illumination (`BspMap::sample_lightgrid`),
//!    with a safe neutral fallback on custom maps lacking a lightgrid or with zeroed cells.
//! 2. Map directional sun rim/wrap tint (`q3map_sun`) modulated by local lightgrid brightness so
//!    sunlit outdoor plumes warm up while dark indoor bunkers remain grounded and dim.
//! 3. Additive proximity illumination from active [`CombatLightPool`] lights (explosions,
//!    flamethrower, burning tanks, muzzle flashes) with smooth inverse-square attenuation.
//!
//! Competitive smoke parity: Covert Ops smoke opacity (`>= 60%` / `smoke_fairness_spec`) is
//! strictly preserved — alpha is locked to `1.0` both on the CPU and in the Hanabi expression
//! graph, and RGB gain is clamped to a safe readability range.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_hanabi::graph::expr::PropertyHandle;
use bevy_hanabi::{EffectProperties, ExprWriter, Value, ValueType, VectorType, WriterExpr};
use etgold_bsp::BspMap;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
use crate::vfx::entity_fx::{EntityFx, EntityFxKind};
use crate::vfx::lights::{ActiveCombatLight, CombatLightPool};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;

/// Name of the `Vec4` `bevy_hanabi` effect property carrying per-emitter RGB lighting gain
/// (alpha channel always `1.0`).
pub const PARTICLE_LIGHT_PROP: &str = "etgold_particle_light";

/// Safe neutral ambient tint used when a custom map has no BSP lightgrid lump or samples a
/// zeroed/unlit void cell (never blacks out smoke).
pub const NEUTRAL_LIGHTGRID_FALLBACK: Vec3 = Vec3::splat(0.82);

/// Minimum RGB gain for [`LitParticleKind::CovertSmoke`] (grounded in dark bunkers while keeping
/// silhouette-blocking readability).
pub const COVERT_SMOKE_MIN_GAIN: f32 = 0.28;

/// Maximum RGB gain for [`LitParticleKind::CovertSmoke`] (prevents blinding over-bright smoke).
pub const COVERT_SMOKE_MAX_GAIN: f32 = 1.55;

/// Minimum RGB gain for non-tactical smoke, dust, and explosion debris.
pub const GENERAL_PARTICLE_MIN_GAIN: f32 = 0.18;

/// Maximum RGB gain for non-tactical smoke, dust, and explosion debris.
pub const GENERAL_PARTICLE_MAX_GAIN: f32 = 1.85;

/// Minimum per-channel change before rewriting [`PARTICLE_LIGHT_PROP`] to avoid unnecessary GPU
/// property buffer uploads on steady frames.
const PARTICLE_LIGHT_EPSILON: f32 = 0.005;

/// Reference luminous power (same scale as `ActiveCombatLight::current_intensity`) producing
/// unit additive combat-light boost at close range.
const COMBAT_LIGHT_REF_INTENSITY: f32 = 140_000.0;

/// Category of a lit particle emitter controlling safe RGB gain clamping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LitParticleKind {
    /// Covert Ops tactical smoke cloud (tightest readability clamp).
    CovertSmoke,
    /// Persistent burning-tank / objective smoke column.
    BurningTankSmoke,
    /// Bullet impact dust, dirt, wood, snow, shockwave, rubble, or smoke trails.
    DustOrDebris,
    /// Lingering explosion smoke or entity smoke columns.
    ExplosionSmoke,
}

impl LitParticleKind {
    /// Safe `(min_gain, max_gain)` RGB multiplier bounds for this particle category.
    #[must_use]
    pub const fn gain_bounds(self) -> (f32, f32) {
        match self {
            Self::CovertSmoke => (COVERT_SMOKE_MIN_GAIN, COVERT_SMOKE_MAX_GAIN),
            Self::BurningTankSmoke | Self::DustOrDebris | Self::ExplosionSmoke => {
                (GENERAL_PARTICLE_MIN_GAIN, GENERAL_PARTICLE_MAX_GAIN)
            }
        }
    }
}

/// Component tagging a `bevy_hanabi` emitter whose [`PARTICLE_LIGHT_PROP`] property is updated
/// live by [`update_particle_lighting_system`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitParticleEmitter {
    pub kind: LitParticleKind,
}

impl LitParticleEmitter {
    /// Creates a new [`LitParticleEmitter`] tag for `kind`.
    #[must_use]
    pub const fn new(kind: LitParticleKind) -> Self {
        Self { kind }
    }
}

/// Optional map sun lighting input (`q3map_sun` / `q3map_sunExt`) for particle rim/wrap shading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleSunInput {
    pub color_linear: Vec3,
}

impl ParticleSunInput {
    /// Extracts [`ParticleSunInput`] from [`VisualLabRuntimeAssets`] when the map defines a sun.
    #[must_use]
    pub fn from_runtime(runtime: Option<&VisualLabRuntimeAssets>) -> Option<Self> {
        let rt = runtime?;
        if !rt.has_sun {
            return None;
        }
        let c = rt.sun_color_linear;
        if !c.is_finite() {
            return None;
        }
        Some(Self {
            color_linear: c.clamp(Vec3::ZERO, Vec3::splat(2.0)),
        })
    }
}

/// Declares [`PARTICLE_LIGHT_PROP`] (`Vec4`, defaulting to `Vec4::ONE`) on `writer`.
pub fn add_particle_light_property(writer: &ExprWriter) -> PropertyHandle {
    writer.add_property(PARTICLE_LIGHT_PROP, Vec4::ONE.into())
}

/// Builds an unfinished `bevy_hanabi` `Vec4` [`WriterExpr`] multiplying RGB by
/// [`PARTICLE_LIGHT_PROP`] while forcing the alpha multiplier to `1.0` on the GPU, so callers can
/// keep composing it (e.g. an age-driven alpha fade).
///
/// When `base_tint_prop` is `Some(tint)`, the resulting expression is `tint * vec4(light.rgb, 1.0)`,
/// preserving both per-instance tint alpha and lifetime gradient opacity.
pub fn particle_light_color_writer_expr(
    writer: &ExprWriter,
    light_prop: PropertyHandle,
    base_tint_prop: Option<PropertyHandle>,
) -> WriterExpr {
    let light_rgb_opaque = writer.prop(light_prop) * writer.lit(Vec4::new(1.0, 1.0, 1.0, 0.0))
        + writer.lit(Vec4::new(0.0, 0.0, 0.0, 1.0));
    match base_tint_prop {
        Some(tint_prop) => writer.prop(tint_prop) * light_rgb_opaque,
        None => light_rgb_opaque,
    }
}

/// Packs a clamped RGB lighting tint into the [`PARTICLE_LIGHT_PROP`] `Vec4` payload with alpha
/// strictly fixed to `1.0`.
#[inline]
#[must_use]
pub fn particle_light_vec4(rgb: Vec3) -> Vec4 {
    Vec4::new(rgb.x, rgb.y, rgb.z, 1.0)
}

/// Computes the per-emitter RGB lighting tint for a particle emitter at `bevy_pos`.
///
/// Combines:
/// 1. Local BSP volumetric lightgrid illumination (falling back to [`NEUTRAL_LIGHTGRID_FALLBACK`]
///    when `bsp` is `None`, the lightgrid lump is empty, or the sampled cells are zeroed).
/// 2. Map sun directional wrap/rim tint modulated by local lightgrid exposure so dark interiors
///    do not receive outdoor sunlight.
/// 3. Additive influence from nearby active [`ActiveCombatLight`]s using smooth
///    `1.0 / (1.0 + d_sq / r_sq)` attenuation.
/// 4. Finite sanitization and safe per-kind gain clamping.
#[must_use]
pub fn compute_particle_light_tint(
    bevy_pos: Vec3,
    kind: LitParticleKind,
    bsp: Option<&BspMap>,
    sun: Option<ParticleSunInput>,
    combat_lights: &[ActiveCombatLight],
) -> Vec3 {
    let (base_rgb, sun_exposure) = sample_base_lightgrid(bsp, bevy_pos);

    let mut rgb = base_rgb;

    if let Some(sun) = sun {
        let sun_rgb =
            sanitize_vec3(sun.color_linear, Vec3::ONE).clamp(Vec3::ZERO, Vec3::splat(2.0));
        rgb += sun_rgb * (0.38 * sun_exposure);
    }

    for light in combat_lights {
        if !light.current_intensity.is_finite()
            || light.current_intensity <= 0.0
            || !light.range.is_finite()
            || !light.pos.is_finite()
        {
            continue;
        }
        let r = light.range.max(16.0);
        let r_sq = r * r;
        let d_sq = bevy_pos.distance_squared(light.pos);
        // Smoothly taper to zero past 2.5x light range so distant lights never bias emitters.
        let cutoff_sq = r_sq * 6.25;
        if d_sq >= cutoff_sq {
            continue;
        }
        let atten = 1.0 / (1.0 + d_sq / r_sq);
        let edge = 1.0 - (d_sq / cutoff_sq);
        let window = edge * edge;
        let strength = (light.current_intensity / COMBAT_LIGHT_REF_INTENSITY).clamp(0.0, 2.2);
        let lin = light.color.to_linear();
        let light_rgb = sanitize_vec3(Vec3::new(lin.red, lin.green, lin.blue), Vec3::ONE)
            .clamp(Vec3::ZERO, Vec3::splat(2.0));
        rgb += light_rgb * (strength * atten * window * 0.85);
    }

    let (min_gain, max_gain) = kind.gain_bounds();
    sanitize_vec3(rgb, NEUTRAL_LIGHTGRID_FALLBACK)
        .clamp(Vec3::splat(min_gain), Vec3::splat(max_gain))
}

fn sample_base_lightgrid(bsp: Option<&BspMap>, bevy_pos: Vec3) -> (Vec3, f32) {
    let Some(bsp) = bsp else {
        return (NEUTRAL_LIGHTGRID_FALLBACK, 0.45);
    };
    if bsp.light_grid.is_empty() || !bevy_pos.is_finite() {
        return (NEUTRAL_LIGHTGRID_FALLBACK, 0.45);
    }

    // Single BSP lightgrid sample (eliminates duplicate `bsp.sample_lightgrid` call).
    let raw = bsp.sample_lightgrid(bevy_to_et_pos(bevy_pos));
    let raw_energy = raw.ambient + raw.directed;
    if !raw_energy.is_finite() || raw_energy.length_squared() <= 1e-6 {
        return (NEUTRAL_LIGHTGRID_FALLBACK, 0.45);
    }

    let combined = raw.ambient + raw.directed * 0.65;
    let lg_rgb = sanitize_vec3(combined, NEUTRAL_LIGHTGRID_FALLBACK).clamp(Vec3::ZERO, Vec3::ONE);
    let luma = lg_rgb.dot(Vec3::new(0.299, 0.587, 0.114));
    // Dark indoor cells (luma <= 0.18) receive zero outdoor sun wrap; sunlit outdoor cells ramp
    // smoothly up to full sun wrap.
    let sun_exposure = ((luma - 0.18) / 0.55).clamp(0.0, 1.0);
    (lg_rgb * 1.15, sun_exposure)
}

#[inline]
fn sanitize_vec3(v: Vec3, fallback: Vec3) -> Vec3 {
    Vec3::new(
        if v.x.is_finite() { v.x } else { fallback.x },
        if v.y.is_finite() { v.y } else { fallback.y },
        if v.z.is_finite() { v.z } else { fallback.z },
    )
}

fn stored_particle_light(props: &EffectProperties) -> Option<Vec4> {
    let val = props.get_stored(PARTICLE_LIGHT_PROP)?;
    if val.value_type() != ValueType::Vector(VectorType::VEC4F) {
        return None;
    }
    match val {
        Value::Vector(v) => Some(v.as_vec4()),
        _ => None,
    }
}

const fn entity_fx_lit_kind(kind: EntityFxKind) -> Option<LitParticleKind> {
    match kind {
        EntityFxKind::MarkerSmoke
        | EntityFxKind::Smoker
        | EntityFxKind::Smoking
        | EntityFxKind::BodySmoke => Some(LitParticleKind::ExplosionSmoke),
        EntityFxKind::RocketTrail | EntityFxKind::BarrelSmoke => {
            Some(LitParticleKind::DustOrDebris)
        }
        EntityFxKind::CovertSmoke
        | EntityFxKind::BurningWreck
        | EntityFxKind::BarrelFire
        | EntityFxKind::AreaFire
        | EntityFxKind::Bubbles
        | EntityFxKind::FlameChunk
        | EntityFxKind::FlamePilot
        | EntityFxKind::FlameStream
        | EntityFxKind::BodyFire => None,
    }
}

/// Precomputed per-frame active combat light terms hoisted outside the emitter loop.
#[derive(Clone, Copy)]
struct PreparedCombatLight {
    pos: Vec3,
    range_sq: f32,
    cutoff_sq: f32,
    /// `sanitized_linear_rgb * (strength * 0.85)`.
    scaled_rgb: Vec3,
}

/// Cached static (lightgrid + sun) lighting state for a lit particle emitter.
#[derive(Clone, Copy)]
struct CachedEmitterLight {
    pos: Vec3,
    kind: LitParticleKind,
    /// Unclamped `base_lightgrid + sun_wrap` RGB before additive combat lights.
    base_rgb: Vec3,
    /// Clamped tint when no combat lights are active.
    static_tint: Vec3,
    /// True once `static_tint` has been applied to the emitter with zero active combat lights.
    synced_static: bool,
}

/// Per-system scratch/cache state for [`update_particle_lighting_system`].
#[derive(Default)]
pub struct ParticleLightingState {
    was_active: bool,
    env_key: Option<(usize, Option<[u32; 3]>)>,
    cache: HashMap<Entity, CachedEmitterLight>,
    hoisted_lights: Vec<PreparedCombatLight>,
}

/// Minimum squared movement before re-sampling the BSP lightgrid for an emitter.
const LIGHTGRID_POS_EPSILON_SQ: f32 = 1e-4;

fn prepare_combat_lights(
    active_lights: &[ActiveCombatLight],
    out: &mut Vec<PreparedCombatLight>,
) {
    out.clear();
    for light in active_lights {
        if !light.current_intensity.is_finite()
            || light.current_intensity <= 0.0
            || !light.range.is_finite()
            || !light.pos.is_finite()
        {
            continue;
        }
        let r = light.range.max(16.0);
        let range_sq = r * r;
        let cutoff_sq = range_sq * 6.25;
        let strength = (light.current_intensity / COMBAT_LIGHT_REF_INTENSITY).clamp(0.0, 2.2);
        let lin = light.color.to_linear();
        let light_rgb = sanitize_vec3(Vec3::new(lin.red, lin.green, lin.blue), Vec3::ONE)
            .clamp(Vec3::ZERO, Vec3::splat(2.0));
        out.push(PreparedCombatLight {
            pos: light.pos,
            range_sq,
            cutoff_sq,
            scaled_rgb: light_rgb * (strength * 0.85),
        });
    }
}

fn sample_static_base_rgb(
    bevy_pos: Vec3,
    bsp: Option<&BspMap>,
    sun: Option<ParticleSunInput>,
) -> Vec3 {
    let (base_rgb, sun_exposure) = sample_base_lightgrid(bsp, bevy_pos);
    let mut rgb = base_rgb;
    if let Some(sun) = sun {
        let sun_rgb =
            sanitize_vec3(sun.color_linear, Vec3::ONE).clamp(Vec3::ZERO, Vec3::splat(2.0));
        rgb += sun_rgb * (0.38 * sun_exposure);
    }
    rgb
}

fn clamp_particle_tint(rgb: Vec3, kind: LitParticleKind) -> Vec3 {
    let (min_gain, max_gain) = kind.gain_bounds();
    sanitize_vec3(rgb, NEUTRAL_LIGHTGRID_FALLBACK)
        .clamp(Vec3::splat(min_gain), Vec3::splat(max_gain))
}

fn apply_prepared_combat_lights(
    bevy_pos: Vec3,
    base_rgb: Vec3,
    kind: LitParticleKind,
    lights: &[PreparedCombatLight],
) -> Vec3 {
    let mut rgb = base_rgb;
    for light in lights {
        let d_sq = bevy_pos.distance_squared(light.pos);
        if d_sq >= light.cutoff_sq {
            continue;
        }
        let atten = 1.0 / (1.0 + d_sq / light.range_sq);
        let edge = 1.0 - (d_sq / light.cutoff_sq);
        let window = edge * edge;
        rgb += light.scaled_rgb * (atten * window);
    }
    clamp_particle_tint(rgb, kind)
}

/// Live `Update` system driving [`PARTICLE_LIGHT_PROP`] on all active lit particle emitters
/// when `r_expParticleLighting` is effectively active (`#307`).
///
/// Automatically resets every emitter to neutral `Vec4::ONE` when Visual Lab is disabled,
/// `VisualPreset::Classic` is active, or the loaded map is in `r_expDisabledMaps`, then takes
/// a zero-work fast path while inactive.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_particle_lighting_system(
    config: Option<Res<VisualLabConfig>>,
    settings: Option<Res<RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    runtime: Option<Res<VisualLabRuntimeAssets>>,
    combat_lights: Option<Res<CombatLightPool>>,
    mut emitters: Query<
        (
            Entity,
            Option<&GlobalTransform>,
            Option<&Transform>,
            Option<&mut EffectProperties>,
            Option<&mut SortedSmokeEmitter>,
            Option<&LitParticleEmitter>,
            Option<&EntityFx>,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
        ),
        Or<(
            With<LitParticleEmitter>,
            With<EntityFx>,
            With<SortedSmokeEmitter>,
        )>,
    >,
    mut state: Local<ParticleLightingState>,
) {
    let preset = settings
        .as_deref()
        .map_or(VisualPreset::EtGold, |s| s.preset);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let active = config
        .as_deref()
        .is_some_and(|cfg| cfg.effective(preset, map_name).particle_lighting);

    if !active {
        if !state.was_active {
            return;
        }
        state.was_active = false;
        state.env_key = None;
        state.cache.clear();
        for (_, _, _, props, sorted_smoke, lit, entity_fx, _, _) in &mut emitters {
            let is_lit = lit.is_some()
                || entity_fx.is_some_and(|efx| entity_fx_lit_kind(efx.kind).is_some());
            if !is_lit {
                continue;
            }
            if let Some(props) = props
                && stored_particle_light(&props) != Some(Vec4::ONE)
            {
                let _ =
                    EffectProperties::set_if_changed(props, PARTICLE_LIGHT_PROP, Vec4::ONE.into());
            }
            if let Some(mut smoke) = sorted_smoke
                && smoke.light_rgb != Vec3::ONE
            {
                smoke.light_rgb = Vec3::ONE;
            }
        }
        return;
    }

    state.was_active = true;
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let bsp_key = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |b| Arc::as_ptr(b) as usize);
    let sun = ParticleSunInput::from_runtime(runtime.as_deref());
    let sun_key = sun.map(|s| {
        [
            s.color_linear.x.to_bits(),
            s.color_linear.y.to_bits(),
            s.color_linear.z.to_bits(),
        ]
    });
    let env_key = Some((bsp_key, sun_key));
    if state.env_key != env_key {
        state.env_key = env_key;
        state.cache.clear();
    }

    let active_lights: &[ActiveCombatLight] = combat_lights
        .as_deref()
        .map_or(&[], CombatLightPool::active_lights);
    let state = &mut *state;
    prepare_combat_lights(active_lights, &mut state.hoisted_lights);
    let has_lights = !state.hoisted_lights.is_empty();

    let mut seen_emitters = 0usize;
    for (entity, gtf, tf, props, sorted_smoke, lit, entity_fx, view_vis, inh_vis) in &mut emitters {
        // Skip PVS-culled, hidden, or off-screen emitters (including idle pooled burst emitters).
        if inh_vis.is_some_and(|v| !v.get()) || view_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        let Some(kind) = lit
            .map(|l| l.kind)
            .or_else(|| entity_fx.and_then(|efx| entity_fx_lit_kind(efx.kind)))
        else {
            continue;
        };
        seen_emitters += 1;
        let pos = gtf.map_or_else(
            || tf.map_or(Vec3::ZERO, |t| t.translation),
            GlobalTransform::translation,
        );

        let entry = match state.cache.get_mut(&entity) {
            Some(cached)
                if cached.kind == kind
                    && cached.pos.distance_squared(pos) <= LIGHTGRID_POS_EPSILON_SQ =>
            {
                if !has_lights && cached.synced_static {
                    continue;
                }
                cached
            }
            _ => {
                let base_rgb = sample_static_base_rgb(pos, bsp, sun);
                let static_tint = clamp_particle_tint(base_rgb, kind);
                state.cache.insert(
                    entity,
                    CachedEmitterLight {
                        pos,
                        kind,
                        base_rgb,
                        static_tint,
                        synced_static: false,
                    },
                );
                state.cache.get_mut(&entity).expect("just inserted")
            }
        };

        let tint = if has_lights {
            entry.synced_static = false;
            apply_prepared_combat_lights(pos, entry.base_rgb, kind, &state.hoisted_lights)
        } else {
            entry.synced_static = true;
            entry.static_tint
        };
        let target = particle_light_vec4(tint);
        if let Some(props) = props
            && !stored_particle_light(&props)
                .is_some_and(|cur| (cur - target).abs().max_element() < PARTICLE_LIGHT_EPSILON)
        {
            let _ = EffectProperties::set_if_changed(props, PARTICLE_LIGHT_PROP, target.into());
        }
        if let Some(mut smoke) = sorted_smoke
            && (smoke.light_rgb - tint).abs().max_element() >= PARTICLE_LIGHT_EPSILON
        {
            smoke.light_rgb = tint;
        }
    }

    if state.cache.len() > seen_emitters * 2 + 32 {
        state.cache.retain(|&e, _| emitters.get(e).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspMap, BspVisData, LUMP_COUNT, LightGrid,
        LightGridCell, LumpDirEntry,
    };

    use super::*;
    use crate::render::visual_lab::{
        register_visual_lab_cvars_system, sync_visual_lab_cvars_system,
    };
    use crate::ui::CvarStore;
    use crate::vfx::lights::{CombatLightKind, SpawnCombatLightEvent};
    use crate::vfx::particles::{SmokeKind, VfxQuality};
    use crate::vfx::smoke::{COVERT_SMOKE_CORE_OPACITY, smoke_fairness_spec};

    fn bsp_with_lightgrid(light_grid: LightGrid) -> BspMap {
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid,
            vis_data: BspVisData::default(),
        }
    }

    fn bunker_and_sunlit_bsp() -> BspMap {
        // Cell (0,0,0) at Bevy (0,0,0): dark indoor bunker.
        // Cell (1,0,0) at Bevy (64,0,0): bright sunlit outdoor courtyard.
        bsp_with_lightgrid(LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [2, 1, 1],
            cells: vec![
                LightGridCell {
                    ambient: [18, 18, 22],
                    directed: [10, 10, 12],
                    lat_long: [0, 0],
                },
                LightGridCell {
                    ambient: [130, 120, 105],
                    directed: [210, 195, 160],
                    lat_long: [0, 0],
                },
            ],
        })
    }

    fn warm_sun() -> ParticleSunInput {
        ParticleSunInput {
            color_linear: Vec3::new(1.0, 0.88, 0.68),
        }
    }

    #[test]
    fn dark_interior_vs_sunlit_exterior_lightgrid_adaptation() {
        let bsp = bunker_and_sunlit_bsp();
        let sun = Some(warm_sun());

        let indoor = compute_particle_light_tint(
            Vec3::ZERO,
            LitParticleKind::CovertSmoke,
            Some(&bsp),
            sun,
            &[],
        );
        let outdoor = compute_particle_light_tint(
            Vec3::new(64.0, 0.0, 0.0),
            LitParticleKind::CovertSmoke,
            Some(&bsp),
            sun,
            &[],
        );

        assert!(
            indoor.x < 0.45 && indoor.y < 0.45 && indoor.z < 0.45,
            "dark bunker smoke should dim meaningfully: {indoor:?}"
        );
        assert!(
            indoor.min_element() >= COVERT_SMOKE_MIN_GAIN,
            "covert smoke must never black out: {indoor:?}"
        );
        assert!(
            outdoor.x > indoor.x * 2.5,
            "sunlit outdoor plume ({outdoor:?}) must be visibly brighter than indoor ({indoor:?})"
        );
        assert!(
            outdoor.x > outdoor.z,
            "warm sun wrap should tint outdoor plume warmer: {outdoor:?}"
        );
    }

    #[test]
    fn nearby_combat_light_adds_warm_boost_and_distant_light_does_not() {
        let bsp = bunker_and_sunlit_bsp();
        let baseline = compute_particle_light_tint(
            Vec3::ZERO,
            LitParticleKind::ExplosionSmoke,
            Some(&bsp),
            None,
            &[],
        );

        let mut pool = CombatLightPool::new(4);
        let _ = pool.try_allocate(
            SpawnCombatLightEvent {
                pos: Vec3::new(40.0, 0.0, 0.0),
                color: Color::srgb(1.0, 0.48, 0.12),
                intensity: 180_000.0,
                range: 260.0,
                duration_sec: 0.45,
                kind: CombatLightKind::Explosion,
            },
            Vec3::ZERO,
        );
        let lit = compute_particle_light_tint(
            Vec3::ZERO,
            LitParticleKind::ExplosionSmoke,
            Some(&bsp),
            None,
            pool.active_lights(),
        );
        assert!(
            lit.x > baseline.x + 0.35,
            "nearby explosion light must brighten red channel: baseline={baseline:?}, lit={lit:?}"
        );
        assert!(
            lit.x > lit.z + 0.25,
            "orange explosion light must tint smoke warm: {lit:?}"
        );

        // Far-away light beyond cutoff contributes nothing.
        let mut far_pool = CombatLightPool::new(4);
        let _ = far_pool.try_allocate(
            SpawnCombatLightEvent {
                pos: Vec3::new(2500.0, 0.0, 0.0),
                color: Color::srgb(1.0, 0.48, 0.12),
                intensity: 300_000.0,
                range: 260.0,
                duration_sec: 0.45,
                kind: CombatLightKind::Explosion,
            },
            Vec3::ZERO,
        );
        let far = compute_particle_light_tint(
            Vec3::ZERO,
            LitParticleKind::ExplosionSmoke,
            Some(&bsp),
            None,
            far_pool.active_lights(),
        );
        assert!((far - baseline).length() < 1e-5);
    }

    #[test]
    fn missing_empty_and_zeroed_lightgrid_fall_back_to_neutral_never_blackout() {
        let none_tint =
            compute_particle_light_tint(Vec3::ZERO, LitParticleKind::CovertSmoke, None, None, &[]);
        let empty_bsp = bsp_with_lightgrid(LightGrid::empty());
        let empty_tint = compute_particle_light_tint(
            Vec3::ZERO,
            LitParticleKind::CovertSmoke,
            Some(&empty_bsp),
            None,
            &[],
        );
        let zeroed_bsp = bsp_with_lightgrid(LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::splat(64.0),
            bounds: [2, 2, 1],
            cells: vec![LightGridCell::default(); 4],
        });
        let zeroed_tint = compute_particle_light_tint(
            Vec3::new(16.0, 0.0, 0.0),
            LitParticleKind::CovertSmoke,
            Some(&zeroed_bsp),
            None,
            &[],
        );

        for (label, tint) in [
            ("none", none_tint),
            ("empty", empty_tint),
            ("zeroed", zeroed_tint),
        ] {
            assert!(
                (tint - NEUTRAL_LIGHTGRID_FALLBACK).length() < 1e-5,
                "{label} lightgrid fallback must match neutral tint: {tint:?}"
            );
            assert!(
                tint.min_element() >= 0.7,
                "{label} lightgrid must never black out smoke: {tint:?}"
            );
        }
    }

    #[test]
    fn covert_smoke_preserves_opacity_invariance_and_clamps_extreme_lighting() {
        // Extreme combat light right on top of a Covert Ops smoke plume.
        let mut pool = CombatLightPool::new(4);
        let _ = pool.try_allocate(
            SpawnCombatLightEvent {
                pos: Vec3::ZERO,
                color: Color::WHITE,
                intensity: 5_000_000.0,
                range: 500.0,
                duration_sec: 1.0,
                kind: CombatLightKind::Explosion,
            },
            Vec3::ZERO,
        );
        let rgb = compute_particle_light_tint(
            Vec3::ZERO,
            LitParticleKind::CovertSmoke,
            None,
            Some(warm_sun()),
            pool.active_lights(),
        );
        let packed = particle_light_vec4(rgb);
        assert_eq!(packed.w, 1.0, "alpha multiplier must stay strictly 1.0");
        assert!(
            rgb.max_element() <= COVERT_SMOKE_MAX_GAIN + 1e-6,
            "covert smoke must clamp blinding gain: {rgb:?}"
        );
        assert!(
            rgb.min_element() >= COVERT_SMOKE_MIN_GAIN - 1e-6,
            "covert smoke must clamp dark floor: {rgb:?}"
        );

        // Cross-quality Covert Ops smoke fairness opacity remains identical across presets.
        for quality in [VfxQuality::Classic, VfxQuality::Enhanced, VfxQuality::Ultra] {
            assert_eq!(
                smoke_fairness_spec(quality, SmokeKind::CovertSmoke).core_opacity,
                COVERT_SMOKE_CORE_OPACITY
            );
        }
    }

    #[test]
    fn cvar_sync_live_toggle_classic_bypass_and_disabled_maps_reset_to_one() {
        let mut app = App::new();
        app.init_resource::<CvarStore>()
            .init_resource::<VisualLabConfig>()
            .init_resource::<VisualLabRuntimeAssets>()
            .init_resource::<RenderSettings>()
            .init_resource::<CombatLightPool>()
            .insert_resource(LoadedMapAssets {
                map_name: Some("oasis".to_owned()),
                bsp: Some(Arc::new(bunker_and_sunlit_bsp())),
                ..Default::default()
            })
            .add_systems(Startup, register_visual_lab_cvars_system)
            .add_systems(
                Update,
                (
                    sync_visual_lab_cvars_system,
                    update_particle_lighting_system.after(sync_visual_lab_cvars_system),
                ),
            );
        {
            let mut rt = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
            rt.has_sun = true;
            rt.sun_color_linear = warm_sun().color_linear;
        }

        let indoor = app
            .world_mut()
            .spawn((
                GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
                EffectProperties::default()
                    .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                LitParticleEmitter::new(LitParticleKind::CovertSmoke),
            ))
            .id();
        let outdoor = app
            .world_mut()
            .spawn((
                GlobalTransform::from(Transform::from_translation(Vec3::new(64.0, 0.0, 0.0))),
                EffectProperties::default()
                    .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                LitParticleEmitter::new(LitParticleKind::DustOrDebris),
            ))
            .id();
        let entity_smoke = app
            .world_mut()
            .spawn((
                GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
                EffectProperties::default(),
                EntityFx {
                    entity_num: 12,
                    kind: EntityFxKind::Smoker,
                },
            ))
            .id();

        let read_light = |app: &App, e: Entity| {
            stored_particle_light(app.world().get::<EffectProperties>(e).unwrap())
        };

        // Default: r_expEnabled 0, r_expParticleLighting 0 -> neutral Vec4::ONE.
        app.update();
        assert_eq!(read_light(&app, indoor), Some(Vec4::ONE));
        assert_eq!(read_light(&app, outdoor), Some(Vec4::ONE));
        assert_eq!(read_light(&app, entity_smoke), None);

        // Enable Visual Lab + r_expParticleLighting live via cvars.
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            cvars.0.set("r_expEnabled", "1").unwrap();
            cvars.0.set("r_expParticleLighting", "1").unwrap();
        }
        app.update();
        let in_on = read_light(&app, indoor).unwrap();
        let out_on = read_light(&app, outdoor).unwrap();
        let efx_on = read_light(&app, entity_smoke).unwrap();
        assert_eq!(in_on.w, 1.0);
        assert_eq!(out_on.w, 1.0);
        assert_eq!(efx_on.w, 1.0);
        assert!(in_on.x < 0.45, "indoor covert smoke dimmed: {in_on:?}");
        assert!(out_on.x > 1.0, "outdoor sunlit dust warmed: {out_on:?}");
        assert!(efx_on.x < 0.45, "entity smoke column dimmed: {efx_on:?}");

        // Switching to Classic preset cleanly bypasses and resets to Vec4::ONE.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert_eq!(read_light(&app, indoor), Some(Vec4::ONE));
        assert_eq!(read_light(&app, outdoor), Some(Vec4::ONE));
        assert_eq!(read_light(&app, entity_smoke), Some(Vec4::ONE));

        // Back to Enhanced re-enables lighting.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::EtGold);
        app.update();
        assert!(read_light(&app, indoor).unwrap().x < 0.45);

        // Listing the map in r_expDisabledMaps bypasses and resets to Vec4::ONE.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_expDisabledMaps", "oasis")
            .unwrap();
        app.update();
        assert_eq!(read_light(&app, indoor), Some(Vec4::ONE));
        assert_eq!(read_light(&app, outdoor), Some(Vec4::ONE));

        // Clearing disabled maps re-enables, then r_expEnabled 0 resets cleanly.
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            cvars.0.set("r_expDisabledMaps", "").unwrap();
        }
        app.update();
        assert!(read_light(&app, indoor).unwrap().x < 0.45);
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            cvars.0.set("r_expEnabled", "0").unwrap();
        }
        app.update();
        assert_eq!(read_light(&app, indoor), Some(Vec4::ONE));
        assert_eq!(read_light(&app, outdoor), Some(Vec4::ONE));
    }
}
