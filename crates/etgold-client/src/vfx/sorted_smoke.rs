//! Back-to-front depth-sorted volumetric smoke billboard simulator and renderer.
//!
//! `bevy_hanabi 0.20` compacts surviving particles every frame with a parallel `atomicAdd` into
//! its indirect draw buffer and does not depth-sort non-ribbon billboards. With high-contrast
//! shaded volumetric flipbooks (`Cloud01` / `WispySmoke01`) and per-puff colour variation, that
//! non-deterministic draw order causes severe frame-to-frame luminance and hue flickering whenever
//! puffs overlap.
//!
//! This module simulates all alpha-blended volumetric smoke emitters (`MarkerSmoke` /
//! `CG_PyroSmokeTrail`, `CovertSmoke`, `BurningTank`, `Smoker`, `Smoking`, `BodySmoke`,
//! `RocketTrail`, `BlastSmoke`, `SmokePuff`) on the CPU in a single bounded pool, sorts active
//! puffs strictly back-to-front by camera view-Z (with deterministic monotonic tie-breaking), and
//! renders each flipbook atlas in one draw call with:
//! - view-aligned rotated billboard expansion in the vertex shader
//!   (`assets/shaders/sorted_smoke.wgsl`),
//! - smooth inter-frame flipbook cross-fading (no discrete frame stepping),
//! - live Visual Lab `#200` soft scene-depth fading (`SoftParticleDepth::image`),
//! - live Visual Lab `#307` BSP lightgrid + sun + combat-light illumination,
//! - deterministic `PresentationClock` + `--seed` PRNG and epoch resets.

use std::borrow::Cow;
use std::collections::HashMap;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::{NoAutoAabb, NoFrustumCulling};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology};
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
use bevy::render::storage::ShaderBuffer;
use bevy::shader::ShaderRef;

use crate::bridge::ClientGameSession;
use crate::render::PresentationClock;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;
use crate::vfx::VfxResetWatch;
use crate::vfx::particles::VfxEffectPresets;
use crate::vfx::smoke::{
    BURNING_TANK_CORE_OPACITY, COVERT_SMOKE_DEFAULT_RADIUS, SMOKE_GREY, SmokeFairnessSpec,
};
use crate::vfx::soft_particles::{
    COVERT_SMOKE_SOFT_FADE_DISTANCE, SOFT_DEPTH_SCALE, SOFT_PARTICLE_FADE_DISTANCE,
    SoftParticleDepth,
};
use crate::vfx::sprites::VfxSpriteKind;

/// Stable handle of the embedded sorted-smoke billboard shader.
pub const SORTED_SMOKE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001201");

/// Embedded WESL source for [`SortedSmokeMaterial`].
pub const SORTED_SMOKE_SHADER_SOURCE: &str = include_str!("../../assets/shaders/sorted_smoke.wgsl");

/// Hard global cap on concurrent depth-sorted smoke particles so untrusted server entity spam can
/// never cause unbounded memory growth or OOM.
pub const MAX_SORTED_SMOKE_PARTICLES: usize = 4096;

/// Initial static quad capacity per smoke atlas bucket (doubles on demand up to
/// [`MAX_SORTED_SMOKE_PARTICLES`], so steady frames never touch `Assets<Mesh>`).
const INITIAL_SMOKE_QUAD_CAPACITY: usize = 64;

/// Number of `vec4<f32>` words per packed [`SortedSmokeParticle`] record (`48` bytes).
const SORTED_SMOKE_PARTICLE_VEC4S: usize = 3;

/// Header byte size (`meta: vec4<f32>`) preceding the particle array in
/// `SortedSmokeParticleBuffer`.
const SORTED_SMOKE_HEADER_BYTES: u64 = 16;

/// Stride in bytes of one packed `SortedSmokeParticle` record (`3 * 16 = 48` bytes).
const SORTED_SMOKE_PARTICLE_STRIDE_BYTES: u64 = 48;

/// Maximum particles a single continuous emitter can emit in one frame (guards dt spikes).
const MAX_EMIT_PER_FRAME: u32 = 32;

#[inline]
const fn smoke_buffer_capacity_bytes(quad_capacity: usize) -> u64 {
    SORTED_SMOKE_HEADER_BYTES + (quad_capacity as u64) * SORTED_SMOKE_PARTICLE_STRIDE_BYTES
}

#[inline]
fn next_smoke_quad_capacity(current: usize, needed: usize) -> usize {
    let target = needed.min(MAX_SORTED_SMOKE_PARTICLES);
    let mut cap = current.max(INITIAL_SMOKE_QUAD_CAPACITY);
    while cap < target {
        cap = cap.saturating_mul(2).min(MAX_SORTED_SMOKE_PARTICLES);
    }
    cap
}

/// Registers the embedded `sorted_smoke.wgsl` shader under [`SORTED_SMOKE_SHADER_HANDLE`].
pub(crate) fn register_sorted_smoke_shader(app: &mut App) {
    crate::render::shader_reload::register_embedded_shader(
        app,
        &SORTED_SMOKE_SHADER_HANDLE,
        "sorted_smoke.wgsl",
        "embedded://etgold_client/sorted_smoke.wesl",
        crate::render::shader_reload::ShaderKind::Wesl,
        SORTED_SMOKE_SHADER_SOURCE,
    );
}

/// Flipbook atlas bucket drawn in a single sorted batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SmokeAtlas {
    /// Embedded CC0 `Cloud01` 8x8 volumetric cloud flipbook.
    Cloud,
    /// Embedded CC0 `WispySmoke01` 8x8 wispy swirling smoke flipbook.
    Wispy,
}

impl SmokeAtlas {
    /// All active smoke atlas buckets.
    pub const ALL: [Self; 2] = [Self::Cloud, Self::Wispy];

    #[must_use]
    pub const fn sprite_kind(self) -> VfxSpriteKind {
        match self {
            Self::Cloud => VfxSpriteKind::SmokePuff,
            Self::Wispy => VfxSpriteKind::SmokeWispy,
        }
    }

    #[must_use]
    pub const fn grid(self) -> UVec2 {
        match self {
            Self::Cloud | Self::Wispy => UVec2::new(8, 8),
        }
    }

    #[must_use]
    pub const fn frame_count(self) -> f32 {
        let g = self.grid();
        (g.x * g.y) as f32
    }

    #[must_use]
    const fn index(self) -> usize {
        match self {
            Self::Cloud => 0,
            Self::Wispy => 1,
        }
    }
}

/// Simulation profile for a [`SortedSmokeEmitter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SortedSmokeEmitterKind {
    /// `CG_PyroSmokeTrail` airstrike/arty marker canisters, spotter trails, landmine warning.
    PyroSmoke,
    /// Covert Ops tactical smoke cloud (preserves exact cross-quality fairness invariants).
    CovertSmoke {
        soft_edge_fade: bool,
        particle_size: f32,
        core_opacity: f32,
    },
    /// Dark billowing smoke column for damaged/destroyed tanks and objectives.
    BurningTank,
    /// Map `target_smoke` (`ET_SMOKER` / `ET_FIRE_COLUMN_SMOKE`).
    Smoker,
    /// Continuous tinted smoke column (`EF_SMOKING`, `BodySmoke`, `CG_GrenadeTrail`).
    SmokeColumn,
    /// Rocket / mortar contrail smoke (`CG_RocketTrail`).
    RocketTrail,
    /// Lingering explosion blast smoke (`BLAST_SMOKE`).
    BlastSmoke,
    /// Short-lived tinted smoke puff (`CG_SmokePuff`, debris dust).
    SmokePuff,
}

impl SortedSmokeEmitterKind {
    /// Atlas used by this smoke emitter kind.
    #[must_use]
    pub const fn atlas(self) -> SmokeAtlas {
        match self {
            Self::BurningTank | Self::RocketTrail => SmokeAtlas::Wispy,
            Self::PyroSmoke
            | Self::CovertSmoke { .. }
            | Self::Smoker
            | Self::SmokeColumn
            | Self::BlastSmoke
            | Self::SmokePuff => SmokeAtlas::Cloud,
        }
    }

    /// Whether this kind is gameplay-critical tactical occlusion smoke (never starved at pool cap).
    #[must_use]
    pub const fn is_tactical(self) -> bool {
        matches!(self, Self::CovertSmoke { .. })
    }
}

/// Component attached to smoke emitter entities (continuous plumes, entity trails, or one-shot
/// bursts) simulated and depth-sorted by [`SortedSmokePool`].
#[derive(Component, Debug, Clone)]
pub struct SortedSmokeEmitter {
    pub kind: SortedSmokeEmitterKind,
    /// Continuous emission toggle (`false` halts new spawns while existing puffs finish fading).
    pub active: bool,
    /// Continuous emission rate in puffs/second (`0.0` for burst-only emitters).
    pub rate: f32,
    /// Fractional spawn accumulator preserved across frame rates.
    pub accum: f32,
    /// Pending one-shot burst particle count (consumed on the next simulation tick).
    pub burst_remaining: u32,
    /// Linear RGBA tint (`Vec4::ONE` when untinted).
    pub tint: Vec4,
    /// Per-emitter RGB lighting gain driven by `r_expParticleLighting` (`Vec3::ONE` when off).
    pub light_rgb: Vec3,
    /// Size scale (`PyroSmoke`) or base/start diameter (`Smoker`, `SmokeColumn`, `SmokePuff`).
    pub size: f32,
    /// End-of-life diameter (`Smoker`).
    pub size_end: f32,
    /// Base drift/rise velocity in Bevy Y-up space.
    pub drift: Vec3,
    /// Per-particle velocity half-range (`Smoker`).
    pub spread: Vec3,
    /// Vector back along the emitter's motion this frame (`PyroSmoke` ribbon continuity).
    pub streak: Vec3,
    /// Lifetime multiplier (`PyroSmoke`, `SmokeColumn`, `SmokePuff`) or exact seconds (`Smoker`).
    pub life_scale: f32,
    /// Lifetime fraction at which `Smoker` puffs begin fading and rolling.
    pub fade_start: f32,
    /// Scene-depth soft fade distance in Quake units.
    pub soft_fade_dist: f32,
    /// Keep emitting even when the emitter is PVS-culled (required for `CovertSmoke` fairness).
    pub simulate_when_culled: bool,
}

impl SortedSmokeEmitter {
    /// Creates a `CG_PyroSmokeTrail` marker/spotter smoke emitter.
    #[must_use]
    pub fn pyro_smoke(rate: f32, tint: Vec4, size: f32, drift: Vec3, life: f32) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::PyroSmoke,
            active: true,
            rate: rate.max(0.0),
            accum: 0.0,
            burst_remaining: 0,
            tint,
            light_rgb: Vec3::ONE,
            size,
            size_end: size,
            drift,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: life.max(0.05),
            fade_start: 0.0,
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }

    /// Creates a Covert Ops tactical smoke emitter honouring `spec`.
    #[must_use]
    pub fn covert_smoke(spec: SmokeFairnessSpec) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::CovertSmoke {
                soft_edge_fade: spec.soft_edge_fade,
                particle_size: spec.particle_size,
                core_opacity: spec.core_opacity,
            },
            active: true,
            rate: spec.spawn_rate,
            accum: 0.0,
            burst_remaining: 0,
            tint: Vec4::ONE,
            light_rgb: Vec3::ONE,
            size: spec.particle_size,
            size_end: spec.particle_size,
            drift: Vec3::ZERO,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: 1.0,
            fade_start: 0.0,
            soft_fade_dist: COVERT_SMOKE_SOFT_FADE_DISTANCE,
            simulate_when_culled: true,
        }
    }

    /// Creates a burning-tank / objective smoke column emitter.
    #[must_use]
    pub fn burning_tank(spec: SmokeFairnessSpec) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::BurningTank,
            active: true,
            rate: spec.spawn_rate,
            accum: 0.0,
            burst_remaining: 0,
            tint: Vec4::ONE,
            light_rgb: Vec3::ONE,
            size: spec.particle_size,
            size_end: spec.particle_size,
            drift: Vec3::ZERO,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: 1.0,
            fade_start: 0.0,
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }

    /// Creates a map `target_smoke` (`ET_SMOKER`) emitter.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn smoker(
        rate: f32,
        tint: Vec4,
        size_start: f32,
        size_end: f32,
        drift: Vec3,
        spread: Vec3,
        life: f32,
        fade: f32,
    ) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::Smoker,
            active: true,
            rate: rate.max(0.0),
            accum: 0.0,
            burst_remaining: 0,
            tint,
            light_rgb: Vec3::ONE,
            size: size_start,
            size_end,
            drift,
            spread,
            streak: Vec3::ZERO,
            life_scale: life.max(0.05),
            fade_start: fade.clamp(0.0, 1.0),
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }

    /// Creates a continuous tinted smoke column (`EF_SMOKING`, `BodySmoke`, `CG_GrenadeTrail`).
    #[must_use]
    pub fn smoke_column(rate: f32, tint: Vec4, size: f32, drift: Vec3, life: f32) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::SmokeColumn,
            active: true,
            rate: rate.max(0.0),
            accum: 0.0,
            burst_remaining: 0,
            tint,
            light_rgb: Vec3::ONE,
            size,
            size_end: size,
            drift,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: life.max(0.05),
            fade_start: 0.0,
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }

    /// Creates a rocket / mortar flight contrail smoke emitter (`CG_RocketTrail`).
    #[must_use]
    pub fn rocket_trail(rate: f32) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::RocketTrail,
            active: true,
            rate: rate.max(0.0),
            accum: 0.0,
            burst_remaining: 0,
            tint: Vec4::ONE,
            light_rgb: Vec3::ONE,
            size: 1.0,
            size_end: 1.0,
            drift: Vec3::ZERO,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: 1.0,
            fade_start: 0.0,
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }

    /// Creates a one-shot lingering blast smoke burst (`BLAST_SMOKE`).
    #[must_use]
    pub fn blast_smoke_burst(count: u32) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::BlastSmoke,
            active: true,
            rate: 0.0,
            accum: 0.0,
            burst_remaining: count,
            tint: Vec4::ONE,
            light_rgb: Vec3::ONE,
            size: 1.0,
            size_end: 1.0,
            drift: Vec3::ZERO,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: 1.0,
            fade_start: 0.0,
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }

    /// Creates a one-shot tinted smoke puff burst (`CG_SmokePuff`, debris dust).
    #[must_use]
    pub fn smoke_puff_burst(count: u32, tint: Vec4, size: f32, drift: Vec3, life: f32) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::SmokePuff,
            active: true,
            rate: 0.0,
            accum: 0.0,
            burst_remaining: count,
            tint,
            light_rgb: Vec3::ONE,
            size,
            size_end: size,
            drift,
            spread: Vec3::ZERO,
            streak: Vec3::ZERO,
            life_scale: life.max(0.05),
            fade_start: 0.0,
            soft_fade_dist: SOFT_PARTICLE_FADE_DISTANCE,
            simulate_when_culled: false,
        }
    }
}

/// GPU uniform of [`SortedSmokeMaterial`] (mirrors `SortedSmokeUniform` in `sorted_smoke.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct SortedSmokeUniform {
    /// `x` = cols, `y` = rows, `z` = frame_count, `w` = looping (`1.0` wrap, `0.0` clamp).
    pub grid: Vec4,
    /// `x` = soft_depth_enabled (`0.0`/`1.0`), `y` = `SOFT_DEPTH_SCALE`, `z`/`w` unused.
    pub soft: Vec4,
}

/// Alpha-blended depth-sorted volumetric flipbook billboard material.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct SortedSmokeMaterial {
    #[uniform(0)]
    pub params: SortedSmokeUniform,
    #[texture(1)]
    #[sampler(2)]
    pub atlas: Option<Handle<Image>>,
    #[texture(3)]
    pub scene_depth: Option<Handle<Image>>,
    #[storage(4, read_only)]
    pub particles: Handle<ShaderBuffer>,
}

impl Material for SortedSmokeMaterial {
    fn vertex_shader() -> ShaderRef {
        SORTED_SMOKE_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        SORTED_SMOKE_SHADER_HANDLE.into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

/// One simulated smoke puff inside [`SortedSmokePool`].
#[derive(Debug, Clone, Copy)]
pub struct SmokeParticle {
    /// Strictly increasing spawn identifier used as a deterministic sort tie-breaker.
    pub spawn_id: u64,
    pub atlas: SmokeAtlas,
    pub kind: SortedSmokeEmitterKind,
    /// Emitter entity that spawned this puff (for live lighting updates while still alive).
    pub emitter: Option<Entity>,
    pub pos: Vec3,
    pub vel: Vec3,
    pub accel: Vec3,
    pub drag: f32,
    pub drag_first: bool,
    pub age: f32,
    pub lifetime: f32,
    pub start_size: f32,
    pub end_size: f32,
    pub scale: f32,
    pub roll_phase: f32,
    pub spin_rate: f32,
    pub spin_start_age: f32,
    pub frame_offset: f32,
    pub base_color: Vec4,
    pub light_rgb: Vec3,
    pub fade_start: f32,
    pub soft_fade_dist: f32,
}

impl SmokeParticle {
    #[inline]
    fn normalized_age(&self) -> f32 {
        (self.age / self.lifetime.max(1e-4)).clamp(0.0, 1.0)
    }

    /// Evaluates current billboard world-space diameter.
    #[must_use]
    pub fn current_size(&self) -> f32 {
        let t = self.normalized_age();
        match self.kind {
            SortedSmokeEmitterKind::PyroSmoke => {
                let ease = t * (2.0 - t);
                self.start_size + (self.end_size - self.start_size) * ease
            }
            SortedSmokeEmitterKind::CovertSmoke { particle_size, .. } => {
                let keys = [
                    (0.0, particle_size * 0.45),
                    (0.3, particle_size),
                    (1.0, particle_size * 1.15),
                ];
                sample_f32_gradient(&keys, t) * self.scale
            }
            SortedSmokeEmitterKind::BurningTank => {
                let keys = [(0.0, 22.0), (0.5, 56.0), (1.0, 94.0)];
                sample_f32_gradient(&keys, t) * self.scale
            }
            SortedSmokeEmitterKind::Smoker
            | SortedSmokeEmitterKind::SmokeColumn
            | SortedSmokeEmitterKind::RocketTrail
            | SortedSmokeEmitterKind::BlastSmoke
            | SortedSmokeEmitterKind::SmokePuff => {
                self.start_size + (self.end_size - self.start_size) * t
            }
        }
    }

    /// Evaluates current billboard roll angle in radians.
    #[must_use]
    pub fn current_roll(&self) -> f32 {
        let spin_age = (self.age - self.spin_start_age).max(0.0);
        self.roll_phase + self.spin_rate * spin_age
    }

    /// Evaluates current linear RGBA vertex colour (base tint * lighting * lifetime gradient).
    #[must_use]
    pub fn current_color(&self) -> [f32; 4] {
        let t = self.normalized_age();
        let lit = Vec4::new(self.light_rgb.x, self.light_rgb.y, self.light_rgb.z, 1.0);
        let c = match self.kind {
            SortedSmokeEmitterKind::PyroSmoke => {
                let keys = [
                    (0.0, [1.0, 1.0, 1.0, 0.0]),
                    (0.06, [1.0, 1.0, 1.0, 1.0]),
                    (0.45, [1.0, 1.0, 1.0, 0.7]),
                    (1.0, [1.0, 1.0, 1.0, 0.0]),
                ];
                self.base_color * lit * sample_vec4_gradient(&keys, t)
            }
            SortedSmokeEmitterKind::CovertSmoke {
                soft_edge_fade,
                core_opacity,
                ..
            } => {
                let grad = if soft_edge_fade {
                    let keys = [
                        (
                            0.0,
                            [SMOKE_GREY + 0.04, SMOKE_GREY + 0.04, SMOKE_GREY + 0.05, 0.0],
                        ),
                        (
                            0.18,
                            [
                                SMOKE_GREY + 0.02,
                                SMOKE_GREY + 0.02,
                                SMOKE_GREY + 0.03,
                                core_opacity,
                            ],
                        ),
                        (
                            0.78,
                            [SMOKE_GREY, SMOKE_GREY, SMOKE_GREY + 0.01, core_opacity],
                        ),
                        (
                            1.0,
                            [SMOKE_GREY - 0.03, SMOKE_GREY - 0.03, SMOKE_GREY - 0.02, 0.0],
                        ),
                    ];
                    sample_vec4_gradient(&keys, t)
                } else {
                    let keys = [
                        (
                            0.0,
                            [
                                SMOKE_GREY + 0.02,
                                SMOKE_GREY + 0.02,
                                SMOKE_GREY + 0.03,
                                core_opacity * 0.5,
                            ],
                        ),
                        (
                            0.12,
                            [
                                SMOKE_GREY + 0.01,
                                SMOKE_GREY + 0.01,
                                SMOKE_GREY + 0.02,
                                core_opacity,
                            ],
                        ),
                        (
                            0.85,
                            [
                                SMOKE_GREY - 0.01,
                                SMOKE_GREY - 0.01,
                                SMOKE_GREY,
                                core_opacity,
                            ],
                        ),
                        (
                            1.0,
                            [SMOKE_GREY - 0.03, SMOKE_GREY - 0.03, SMOKE_GREY - 0.02, 0.0],
                        ),
                    ];
                    sample_vec4_gradient(&keys, t)
                };
                grad * lit
            }
            SortedSmokeEmitterKind::BurningTank => {
                let keys = [
                    (0.0, [0.24, 0.16, 0.10, 0.0]),
                    (0.15, [0.12, 0.11, 0.11, BURNING_TANK_CORE_OPACITY]),
                    (0.75, [0.08, 0.08, 0.09, BURNING_TANK_CORE_OPACITY * 0.65]),
                    (1.0, [0.06, 0.06, 0.07, 0.0]),
                ];
                sample_vec4_gradient(&keys, t) * lit
            }
            SortedSmokeEmitterKind::Smoker => {
                let alpha = ((1.0 - t) / (1.0 - self.fade_start).max(1e-3)).clamp(0.0, 1.0);
                let mut out = self.base_color * lit;
                out.w *= alpha;
                out
            }
            SortedSmokeEmitterKind::SmokeColumn => {
                let keys = [
                    (0.0, [1.0, 1.0, 1.0, 0.0]),
                    (0.1, [1.0, 1.0, 1.0, 1.0]),
                    (0.75, [1.0, 1.0, 1.0, 0.6]),
                    (1.0, [1.0, 1.0, 1.0, 0.0]),
                ];
                self.base_color * lit * sample_vec4_gradient(&keys, t)
            }
            SortedSmokeEmitterKind::RocketTrail => {
                let keys = [
                    (0.0, [0.85, 0.45, 0.18, 0.0]),
                    (0.06, [0.42, 0.28, 0.20, 0.70]),
                    (0.20, [0.22, 0.21, 0.20, 0.64]),
                    (1.0, [0.30, 0.29, 0.28, 0.0]),
                ];
                sample_vec4_gradient(&keys, t) * lit
            }
            SortedSmokeEmitterKind::BlastSmoke => {
                let keys = [
                    (0.0, [0.55, 0.28, 0.14, 0.0]),
                    (0.10, [0.24, 0.18, 0.15, 0.78]),
                    (0.38, [0.16, 0.15, 0.15, 0.64]),
                    (0.75, [0.22, 0.21, 0.20, 0.42]),
                    (1.0, [0.26, 0.25, 0.24, 0.0]),
                ];
                sample_vec4_gradient(&keys, t) * lit
            }
            SortedSmokeEmitterKind::SmokePuff => {
                let keys = [
                    (0.0, [1.0, 1.0, 1.0, 0.0]),
                    (0.15, [1.0, 1.0, 1.0, 1.0]),
                    (1.0, [1.0, 1.0, 1.0, 0.0]),
                ];
                self.base_color * lit * sample_vec4_gradient(&keys, t)
            }
        };
        [
            c.x.max(0.0),
            c.y.max(0.0),
            c.z.max(0.0),
            c.w.clamp(0.0, 1.0),
        ]
    }

    /// Continuous flipbook frame position for smooth GPU inter-frame blending.
    #[must_use]
    pub fn current_frame(&self) -> f32 {
        let count = self.atlas.frame_count();
        let t = self.normalized_age();
        (self.frame_offset + t * count) % count
    }
}

/// Fast deterministic SplitMix64 PRNG (zero external crate dependency, reproducible under
/// `--seed`).
#[derive(Debug, Clone)]
struct SmokeRng {
    state: u64,
}

impl Default for SmokeRng {
    fn default() -> Self {
        Self {
            state: 0x517C_C1B7_2722_0A95,
        }
    }
}

impl SmokeRng {
    fn reseed(&mut self, seed: u64) {
        self.state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    fn f32_01(&mut self) -> f32 {
        // 24-bit mantissa precision.
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    #[inline]
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32_01()
    }

    #[inline]
    fn vec3_box(&mut self, min: Vec3, max: Vec3) -> Vec3 {
        Vec3::new(
            self.range(min.x, max.x),
            self.range(min.y, max.y),
            self.range(min.z, max.z),
        )
    }

    /// Uniform point inside a unit sphere volume (rejection-free cube-root radius).
    fn unit_sphere_volume(&mut self) -> Vec3 {
        let dir = self.unit_sphere_surface();
        let r = self.f32_01().cbrt();
        dir * r
    }

    /// Uniform unit direction on the unit sphere surface.
    fn unit_sphere_surface(&mut self) -> Vec3 {
        let z = self.range(-1.0, 1.0);
        let phi = self.range(0.0, std::f32::consts::TAU);
        let r = (1.0 - z * z).max(0.0).sqrt();
        Vec3::new(r * phi.cos(), z, r * phi.sin())
    }
}

/// Sentinel index representing an empty link in [`SortedSmokePool`]'s O(1) FIFO lists.
const FIFO_NONE: usize = usize::MAX;

/// Doubly-linked FIFO pointers kept in 1-to-1 lockstep with `SortedSmokePool::particles` so
/// both cap eviction and `swap_remove` expiry run in strict O(1) time (#124).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParticleLink {
    prev: usize,
    next: usize,
}

impl ParticleLink {
    const EMPTY: Self = Self {
        prev: FIFO_NONE,
        next: FIFO_NONE,
    };
}

impl Default for ParticleLink {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Head/tail cursor pair for an O(1) intrusive FIFO queue over `SortedSmokePool::particles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParticleFifo {
    head: usize,
    tail: usize,
}

impl ParticleFifo {
    const EMPTY: Self = Self {
        head: FIFO_NONE,
        tail: FIFO_NONE,
    };
}

impl Default for ParticleFifo {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Global bounded pool of simulated smoke particles shared across all sorted smoke emitters.
#[derive(Resource, Debug, Default)]
pub struct SortedSmokePool {
    particles: Vec<SmokeParticle>,
    /// Intrusive FIFO links parallel to `particles` (`links.len() == particles.len()`).
    links: Vec<ParticleLink>,
    /// Oldest-to-newest O(1) FIFO of decorative (`!is_tactical()`) particle indices.
    deco_fifo: ParticleFifo,
    /// Oldest-to-newest O(1) FIFO of tactical (`CovertSmoke`) particle indices.
    tactical_fifo: ParticleFifo,
    rng: SmokeRng,
    next_spawn_id: u64,
    reset: VfxResetWatch,
    /// Scratch sort indices per atlas bucket (reused every frame to avoid allocations).
    sort_scratch: [Vec<(f32, u64, usize)>; 2],
    /// Scratch GPU particle buffer (`1` header `vec4<f32>` + `3` `vec4<f32>` per active puff).
    gpu_particles: Vec<[f32; 4]>,
    /// Last observed per-emitter `light_rgb` so steady frames skip per-particle light sync (#95).
    emitter_light_cache: HashMap<Entity, Vec3>,
    /// Emitters whose `light_rgb` changed this frame (reused scratch map).
    changed_emitter_lights: HashMap<Entity, Vec3>,
}

impl SortedSmokePool {
    /// Returns the number of currently alive smoke particles across all atlases.
    #[must_use]
    pub fn len(&self) -> usize {
        self.particles.len()
    }

    /// Returns `true` when no depth-sorted smoke particles are alive.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.particles.is_empty()
    }

    /// Read-only slice of alive particles (for diagnostics / tests).
    #[must_use]
    pub fn particles(&self) -> &[SmokeParticle] {
        &self.particles
    }

    /// Drops every active smoke particle (level teardown, disconnect, or capture epoch reset).
    pub fn clear(&mut self) {
        self.particles.clear();
        self.links.clear();
        self.deco_fifo = ParticleFifo::EMPTY;
        self.tactical_fifo = ParticleFifo::EMPTY;
        self.emitter_light_cache.clear();
        self.changed_emitter_lights.clear();
    }

    #[inline]
    fn fifo_mut(&mut self, tactical: bool) -> &mut ParticleFifo {
        if tactical {
            &mut self.tactical_fifo
        } else {
            &mut self.deco_fifo
        }
    }

    #[inline]
    fn fifo_push_back(&mut self, tactical: bool, idx: usize) {
        let prev_tail = self.fifo_mut(tactical).tail;
        self.links[idx] = ParticleLink {
            prev: prev_tail,
            next: FIFO_NONE,
        };
        if prev_tail != FIFO_NONE {
            self.links[prev_tail].next = idx;
        } else {
            self.fifo_mut(tactical).head = idx;
        }
        self.fifo_mut(tactical).tail = idx;
    }

    #[inline]
    fn fifo_unlink(&mut self, tactical: bool, idx: usize) {
        let link = self.links[idx];
        if link.prev != FIFO_NONE {
            self.links[link.prev].next = link.next;
        } else {
            self.fifo_mut(tactical).head = link.next;
        }
        if link.next != FIFO_NONE {
            self.links[link.next].prev = link.prev;
        } else {
            self.fifo_mut(tactical).tail = link.prev;
        }
        self.links[idx] = ParticleLink::EMPTY;
    }

    #[inline]
    fn fifo_pop_front(&mut self, tactical: bool) -> Option<usize> {
        let head = self.fifo_mut(tactical).head;
        if head == FIFO_NONE {
            return None;
        }
        self.fifo_unlink(tactical, head);
        Some(head)
    }

    /// Removes expired particle `idx` in O(1) while keeping both FIFO queues intact.
    fn swap_remove_particle(&mut self, idx: usize) {
        let tactical = self.particles[idx].kind.is_tactical();
        self.fifo_unlink(tactical, idx);
        let last = self.particles.len() - 1;
        self.particles.swap_remove(idx);
        self.links.swap_remove(idx);
        if idx != last {
            let moved_tactical = self.particles[idx].kind.is_tactical();
            let moved_link = self.links[idx];
            if moved_link.prev != FIFO_NONE {
                self.links[moved_link.prev].next = idx;
            } else {
                self.fifo_mut(moved_tactical).head = idx;
            }
            if moved_link.next != FIFO_NONE {
                self.links[moved_link.next].prev = idx;
            } else {
                self.fifo_mut(moved_tactical).tail = idx;
            }
        }
    }

    /// Pushes a newly spawned particle in O(1), enforcing [`MAX_SORTED_SMOKE_PARTICLES`] while
    /// keeping tactical [`SortedSmokeEmitterKind::CovertSmoke`] puffs prioritized over decorative
    /// smoke (#124).
    fn push_particle(&mut self, particle: SmokeParticle) {
        let tactical = particle.kind.is_tactical();
        if self.particles.len() < MAX_SORTED_SMOKE_PARTICLES {
            let idx = self.particles.len();
            self.particles.push(particle);
            self.links.push(ParticleLink::EMPTY);
            self.fifo_push_back(tactical, idx);
            return;
        }
        if tactical {
            // Evict the oldest decorative puff first, else the oldest tactical puff.
            let victim = self
                .fifo_pop_front(false)
                .or_else(|| self.fifo_pop_front(true));
            if let Some(idx) = victim {
                self.particles[idx] = particle;
                self.fifo_push_back(true, idx);
            }
        } else if let Some(idx) = self.fifo_pop_front(false) {
            self.particles[idx] = particle;
            self.fifo_push_back(false, idx);
        }
    }

    /// Spawns one particle from `emitter` located at `gtf`.
    fn spawn_from_emitter(
        &mut self,
        entity: Entity,
        emitter: &SortedSmokeEmitter,
        gtf: &GlobalTransform,
    ) {
        let origin = gtf.translation();
        let (scale_vec, rot, _) = gtf.to_scale_rotation_translation();
        let scale = scale_vec.x.abs().clamp(0.1, 8.0);
        let atlas = emitter.kind.atlas();
        let frame_offset = self.rng.range(0.0, atlas.frame_count());
        let spawn_id = self.next_spawn_id;
        self.next_spawn_id = self.next_spawn_id.wrapping_add(1);

        let particle = match emitter.kind {
            SortedSmokeEmitterKind::PyroSmoke => {
                let jitter = self
                    .rng
                    .vec3_box(Vec3::new(-6.0, -2.0, -6.0), Vec3::new(6.0, 6.0, 6.0));
                let along = emitter.streak * self.rng.f32_01();
                let billow = self
                    .rng
                    .vec3_box(Vec3::new(-14.0, -4.0, -14.0), Vec3::new(14.0, 10.0, 14.0));
                let white_mix = self.rng.f32_01();
                let base_rgb = Vec3::new(
                    emitter.tint.x + (1.0 - emitter.tint.x) * white_mix,
                    emitter.tint.y + (1.0 - emitter.tint.y) * white_mix,
                    emitter.tint.z + (1.0 - emitter.tint.z) * white_mix,
                );
                let start_size = 16.0 * emitter.size.max(0.25);
                let end_size = self.rng.range(50.0, 270.0) * emitter.size.max(0.05);
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + jitter + along,
                    vel: billow + emitter.drift,
                    accel: Vec3::new(0.0, 3.0, 0.0),
                    drag: 0.35,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(4.8, 7.6) * emitter.life_scale.max(0.05),
                    start_size,
                    end_size,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::new(base_rgb.x, base_rgb.y, base_rgb.z, emitter.tint.w),
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::CovertSmoke { particle_size, .. } => {
                let offset =
                    self.rng.unit_sphere_volume() * (COVERT_SMOKE_DEFAULT_RADIUS * 0.55 * scale);
                let vel_dir = offset.normalize_or_zero();
                let vel_dir = if vel_dir.length_squared() > 1e-6 {
                    vel_dir
                } else {
                    self.rng.unit_sphere_surface()
                };
                let speed = self.rng.range(14.0, 38.0) * scale;
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel: vel_dir * speed,
                    accel: Vec3::new(0.0, 12.0, 0.0),
                    drag: 1.8,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(2.4, 3.6),
                    start_size: particle_size * 0.45 * scale,
                    end_size: particle_size * 1.15 * scale,
                    scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.25, 0.25),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::BurningTank => {
                let offset = self.rng.unit_sphere_volume() * (18.0 * scale);
                let vel = self
                    .rng
                    .vec3_box(Vec3::new(-18.0, 52.0, -18.0), Vec3::new(18.0, 96.0, 18.0));
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(14.0, 18.0, 6.0),
                    drag: 0.45,
                    drag_first: true,
                    age: 0.0,
                    lifetime: self.rng.range(2.8, 4.5),
                    start_size: 22.0 * scale,
                    end_size: 94.0 * scale,
                    scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::Smoker => {
                let offset = self.rng.unit_sphere_volume() * 0.5;
                let jitter = self.rng.vec3_box(Vec3::NEG_ONE, Vec3::ONE) * emitter.spread;
                let lifetime = emitter.life_scale.max(0.05);
                let spin_rate = self.rng.range(
                    4.0_f32 * 12.5_f32.to_radians(),
                    12.0_f32 * 12.5_f32.to_radians(),
                );
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel: jitter + emitter.drift,
                    accel: Vec3::ZERO,
                    drag: 0.0,
                    drag_first: false,
                    age: 0.0,
                    lifetime,
                    start_size: emitter.size,
                    end_size: emitter.size_end,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate,
                    spin_start_age: emitter.fade_start * lifetime,
                    frame_offset,
                    base_color: emitter.tint,
                    light_rgb: emitter.light_rgb,
                    fade_start: emitter.fade_start,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::SmokeColumn => {
                let offset = self.rng.unit_sphere_volume() * 5.0;
                let vel = self
                    .rng
                    .vec3_box(Vec3::new(-8.0, 6.0, -8.0), Vec3::new(8.0, 18.0, 8.0))
                    + emitter.drift;
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 6.0, 0.0),
                    drag: 0.25,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(0.8, 1.3) * emitter.life_scale.max(0.05),
                    start_size: emitter.size * 0.3,
                    end_size: emitter.size,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: emitter.tint,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::RocketTrail => {
                let offset = self.rng.unit_sphere_volume() * 2.0;
                let vel = self.rng.unit_sphere_surface() * self.rng.range(3.0, 12.0);
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 10.0, 0.0),
                    drag: 0.5,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(0.8, 2.3),
                    start_size: 5.0,
                    end_size: 32.0,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::BlastSmoke => {
                let offset = rot * (self.rng.unit_sphere_volume() * (22.0 * scale));
                let vel =
                    rot * (self.rng.unit_sphere_surface() * self.rng.range(18.0, 72.0) * scale);
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 44.0, 0.0),
                    drag: 0.8,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(2.6, 4.6),
                    start_size: 28.0 * scale,
                    end_size: 126.0 * scale,
                    scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
            SortedSmokeEmitterKind::SmokePuff => {
                let offset = self.rng.unit_sphere_volume() * 3.0;
                let vel = self
                    .rng
                    .vec3_box(Vec3::new(-8.0, 4.0, -8.0), Vec3::new(8.0, 16.0, 8.0))
                    + emitter.drift;
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 14.0, 0.0),
                    drag: 0.6,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(0.8, 1.2) * emitter.life_scale.max(0.05),
                    start_size: emitter.size * 0.45,
                    end_size: emitter.size * 1.6,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: emitter.tint,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                }
            }
        };
        self.push_particle(particle);
    }
}

/// Persistent static mesh + storage buffer + material + entity handle for one [`SmokeAtlas`] draw
/// batch (#95).
#[derive(Debug, Clone)]
struct AtlasRenderBucket {
    entity: Entity,
    mesh: Handle<Mesh>,
    buffer: Handle<ShaderBuffer>,
    material: Handle<SortedSmokeMaterial>,
    quad_capacity: usize,
    gpu_capacity_bytes: u64,
    visible: bool,
}

/// Holds the per-atlas mesh entities drawn each frame after back-to-front depth sorting.
#[derive(Resource, Debug, Default)]
pub struct SortedSmokeRenderer {
    buckets: [Option<AtlasRenderBucket>; 2],
}

/// Builds a static GPU-only quad mesh for up to `quad_capacity` depth-sorted smoke billboards.
/// Each vertex packs `(particle_idx, corner_x, corner_y)` in `ATTRIBUTE_POSITION` with static
/// `Indices::U16` (`MAX_SORTED_SMOKE_PARTICLES * 4 = 16384 <= 65535`), so `sorted_smoke.wgsl`
/// pulls compact 48-byte per-particle records from `SortedSmokeMaterial::particles` and steady
/// frames never touch `Assets<Mesh>` (#95).
fn build_static_quad_mesh(quad_capacity: usize) -> Mesh {
    let cap = quad_capacity.clamp(1, MAX_SORTED_SMOKE_PARTICLES);
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(cap * 4);
    let mut indices: Vec<u16> = Vec::with_capacity(cap * 6);
    for q in 0..cap {
        let p_idx = q as f32;
        let base = (q * 4) as u16;
        // CCW camera-facing quad: BL, BR, TR, TL.
        positions.extend_from_slice(&[
            [p_idx, -1.0, -1.0],
            [p_idx, 1.0, -1.0],
            [p_idx, 1.0, 1.0],
            [p_idx, -1.0, 1.0],
        ]);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_indices(Indices::U16(indices));
    mesh
}

/// Allocates the per-atlas GPU particle storage buffer sized for `quad_capacity` records.
fn build_smoke_storage_buffer(quad_capacity: usize) -> ShaderBuffer {
    let cap = quad_capacity.clamp(1, MAX_SORTED_SMOKE_PARTICLES);
    let mut buf = ShaderBuffer::new(
        vec![[0.0_f32; 4]; 1 + cap * SORTED_SMOKE_PARTICLE_VEC4S],
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    buf.label = Cow::Borrowed("sorted_smoke_particles");
    buf
}

/// Writes active packed particle records into `buffer` while keeping its GPU `buffer_size` fixed
/// at `gpu_capacity_bytes` so Bevy's `GpuShaderBuffer` updates the GPU buffer in place via
/// `queue.write_buffer` with zero GPU reallocation and zero bind-group invalidation (#95).
fn upload_sorted_smoke_particles(
    buffer: &mut ShaderBuffer,
    records: &[[f32; 4]],
    gpu_capacity_bytes: u64,
) {
    buffer.clear();
    buffer.extend_from_slice(records);
    buffer.resize_buffer(gpu_capacity_bytes);
}

/// `Startup` (after `init_vfx_presets`): spawns the persistent per-atlas billboard mesh entities.
pub fn init_sorted_smoke_renderer_system(
    mut commands: Commands,
    presets: Option<Res<VfxEffectPresets>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut buffers: Option<ResMut<Assets<ShaderBuffer>>>,
    mut materials: Option<ResMut<Assets<SortedSmokeMaterial>>>,
    mut renderer: ResMut<SortedSmokeRenderer>,
) {
    let (Some(presets), Some(meshes), Some(buffers), Some(materials)) = (
        presets.as_deref(),
        meshes.as_deref_mut(),
        buffers.as_deref_mut(),
        materials.as_deref_mut(),
    ) else {
        return;
    };

    let initial_cap = INITIAL_SMOKE_QUAD_CAPACITY;
    let initial_bytes = smoke_buffer_capacity_bytes(initial_cap);
    for atlas in SmokeAtlas::ALL {
        let grid = atlas.grid();
        let mesh = meshes.add(build_static_quad_mesh(initial_cap));
        let buffer = buffers.add(build_smoke_storage_buffer(initial_cap));
        let material = materials.add(SortedSmokeMaterial {
            params: SortedSmokeUniform {
                grid: Vec4::new(grid.x as f32, grid.y as f32, atlas.frame_count(), 1.0),
                soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
            },
            atlas: Some(presets.sprites.handle(atlas.sprite_kind()).clone()),
            scene_depth: None,
            particles: buffer.clone(),
        });
        let entity = commands
            .spawn((
                Name::new(format!("SortedSmoke_{atlas:?}")),
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material.clone()),
                Transform::IDENTITY,
                Visibility::Hidden,
                Aabb::default(),
                NoAutoAabb,
                NoFrustumCulling,
                NotShadowCaster,
                NotShadowReceiver,
            ))
            .id();
        renderer.buckets[atlas.index()] = Some(AtlasRenderBucket {
            entity,
            mesh,
            buffer,
            material,
            quad_capacity: initial_cap,
            gpu_capacity_bytes: initial_bytes,
            visible: false,
        });
    }
}

/// `Update` (after `entity_fx`, `handle_spawn_vfx_events`, `tick_smoke_plumes`, and
/// `update_particle_lighting_system`): integrates alive smoke particles, spawns new puffs from
/// active [`SortedSmokeEmitter`]s, and syncs live per-emitter lighting in O(E) per frame.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn simulate_sorted_smoke_system(
    (time, clock): (Res<Time>, Option<Res<PresentationClock>>),
    (loaded_map, session): (Option<Res<LoadedMapAssets>>, Option<Res<ClientGameSession>>),
    mut pool: ResMut<SortedSmokePool>,
    mut emitters: Query<(
        Entity,
        &mut SortedSmokeEmitter,
        Option<&GlobalTransform>,
        Option<&Transform>,
        Option<&InheritedVisibility>,
    )>,
    mut last_clock_epoch: Local<u64>,
    mut seeded_for_clock: Local<Option<u64>>,
) {
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let epoch_reset = PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if pool.reset.poll(loaded_map.as_deref(), connected) || epoch_reset {
        pool.clear();
        if epoch_reset {
            *seeded_for_clock = None;
        }
    }

    if let Some(seed) = clock.as_deref().and_then(PresentationClock::effective_seed)
        && *seeded_for_clock != Some(seed)
    {
        *seeded_for_clock = Some(seed);
        pool.rng.reseed(seed ^ 0x534D_4F4B_455F_5631);
        pool.next_spawn_id = 0;
    }

    let dt = crate::vfx::clamp_visual_dt(PresentationClock::resolve_delta_secs(
        clock.as_deref(),
        &time,
    ));

    // 1. Refresh per-emitter lighting once per frame in O(E) so the particle loop performs zero
    //    ECS `emitters.get(...)` lookups (#95).
    let pool = &mut *pool;
    pool.changed_emitter_lights.clear();
    if !pool.particles.is_empty() {
        let mut emitter_count = 0usize;
        for (entity, em, _, _, _) in &emitters {
            emitter_count += 1;
            let changed = pool
                .emitter_light_cache
                .get(&entity)
                .is_none_or(|&prev| prev != em.light_rgb);
            if changed {
                pool.emitter_light_cache.insert(entity, em.light_rgb);
                pool.changed_emitter_lights.insert(entity, em.light_rgb);
            }
        }
        if pool.emitter_light_cache.len() > emitter_count.saturating_mul(2) + 16 {
            pool.emitter_light_cache
                .retain(|entity, _| emitters.contains(*entity));
        }
    }

    // 2. Advance existing particles, apply any changed emitter lighting, and reap expired puffs.
    let has_light_updates = !pool.changed_emitter_lights.is_empty();
    if dt > 0.0 {
        let mut i = 0;
        while i < pool.particles.len() {
            if pool.particles[i].age + dt >= pool.particles[i].lifetime {
                pool.swap_remove_particle(i);
                continue;
            }
            let p = &mut pool.particles[i];
            p.age += dt;
            if p.drag_first {
                if p.drag > 0.0 {
                    p.vel *= (1.0 - p.drag * dt).max(0.0);
                }
                p.vel += p.accel * dt;
            } else {
                p.vel += p.accel * dt;
                if p.drag > 0.0 {
                    p.vel *= (1.0 - p.drag * dt).max(0.0);
                }
            }
            p.pos += p.vel * dt;
            if has_light_updates
                && let Some(emitter_ent) = p.emitter
                && let Some(&rgb) = pool.changed_emitter_lights.get(&emitter_ent)
            {
                p.light_rgb = rgb;
            }
            i += 1;
        }
    } else if has_light_updates {
        for p in &mut pool.particles {
            if let Some(emitter_ent) = p.emitter
                && let Some(&rgb) = pool.changed_emitter_lights.get(&emitter_ent)
            {
                p.light_rgb = rgb;
            }
        }
    }

    // 3. Spawn new particles from active emitters in deterministic order when seeded.
    let mut spawn_list: Vec<(Entity, GlobalTransform, u32)> = Vec::new();
    for (entity, mut em, gtf, tf, inh_vis) in &mut emitters {
        let hidden = inh_vis.is_some_and(|v| !v.get());
        if hidden && !em.simulate_when_culled {
            continue;
        }
        let world_gtf = gtf
            .copied()
            .or_else(|| tf.map(|t| GlobalTransform::from(*t)))
            .unwrap_or(GlobalTransform::IDENTITY);

        let mut count = 0u32;
        if em.burst_remaining > 0 {
            count = count.saturating_add(em.burst_remaining.min(MAX_SORTED_SMOKE_PARTICLES as u32));
            em.burst_remaining = 0;
        }
        if em.active && em.rate > 0.0 && dt > 0.0 {
            let interval = 1.0 / em.rate;
            count = count.saturating_add(crate::vfx::advance_spawn_accumulator(
                &mut em.accum,
                dt,
                interval,
                MAX_EMIT_PER_FRAME,
            ));
        }
        if count > 0 {
            spawn_list.push((entity, world_gtf, count));
        }
    }

    if clock
        .as_deref()
        .and_then(PresentationClock::effective_seed)
        .is_some()
        && spawn_list.len() > 1
    {
        spawn_list.sort_by_key(|(_, gtf, _)| {
            let p = gtf.translation();
            let q = |v: f32| {
                if v.is_finite() {
                    (v * 4.0).round() as i32
                } else {
                    0
                }
            };
            (q(p.x), q(p.y), q(p.z))
        });
    }

    for (entity, world_gtf, count) in spawn_list {
        if let Ok((_, em, _, _, _)) = emitters.get(entity) {
            let em_snapshot = em.clone();
            pool.emitter_light_cache
                .insert(entity, em_snapshot.light_rgb);
            for _ in 0..count {
                pool.spawn_from_emitter(entity, &em_snapshot, &world_gtf);
            }
        }
    }
}

/// `PostUpdate` (after camera transform propagation and `sync_soft_particle_depth_system`):
/// sorts all active smoke particles back-to-front along the main camera's view-Z axis, uploads
/// compact 48-byte particle records into each atlas's GPU storage buffer without touching the
/// static quad mesh on steady frames, and synchronizes `SoftParticleDepth::image`.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn build_sorted_smoke_meshes_system(
    mut pool: ResMut<SortedSmokePool>,
    mut renderer: ResMut<SortedSmokeRenderer>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut buffers: Option<ResMut<Assets<ShaderBuffer>>>,
    mut materials: Option<ResMut<Assets<SortedSmokeMaterial>>>,
    soft_depth: Option<Res<SoftParticleDepth>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut vis_query: Query<(&mut Visibility, Option<&mut Aabb>)>,
) {
    if meshes.is_none() || materials.is_none() {
        return;
    }
    let Some(buffers) = buffers.as_deref_mut() else {
        return;
    };

    let (cam_pos, cam_fwd) = cameras
        .iter()
        .next()
        .map_or((Vec3::ZERO, Vec3::NEG_Z), |gtf| {
            (gtf.translation(), *gtf.forward())
        });

    let depth_img = soft_depth.as_deref().and_then(|d| d.image.clone());
    let soft_enabled = if depth_img.is_some() { 1.0 } else { 0.0 };

    // Partition alive particles by atlas and compute planar camera view-Z depth.
    let pool = &mut *pool;
    for scratch in &mut pool.sort_scratch {
        scratch.clear();
    }
    for (idx, p) in pool.particles.iter().enumerate() {
        let depth = (p.pos - cam_pos).dot(cam_fwd);
        let size = p.current_size();
        // Cull puffs strictly behind the camera plane with full radius margin.
        if depth < -size {
            continue;
        }
        pool.sort_scratch[p.atlas.index()].push((depth, p.spawn_id, idx));
    }

    for atlas in SmokeAtlas::ALL {
        let Some(bucket) = renderer.buckets[atlas.index()].as_mut() else {
            continue;
        };

        // Keep material soft-depth binding synced even when toggling Visual Lab live without
        // marking the material asset mutated on steady frames.
        let needs_mat_update = materials
            .as_deref()
            .and_then(|mats| mats.get(&bucket.material))
            .is_some_and(|mat| {
                mat.scene_depth != depth_img || (mat.params.soft.x - soft_enabled).abs() > 0.5
            });
        if needs_mat_update
            && let Some(mut mat) = materials
                .as_deref_mut()
                .and_then(|mats| mats.get_mut(&bucket.material))
        {
            mat.scene_depth = depth_img.clone();
            mat.params.soft.x = soft_enabled;
        }

        let entries = &mut pool.sort_scratch[atlas.index()];
        if entries.is_empty() {
            if bucket.visible {
                bucket.visible = false;
                if let Ok((mut vis, _)) = vis_query.get_mut(bucket.entity) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            continue;
        }

        // Strict back-to-front painter's order (largest view-Z first; older `spawn_id` first on
        // ties).
        entries.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let count = entries.len().min(MAX_SORTED_SMOKE_PARTICLES);
        pool.gpu_particles.clear();
        pool.gpu_particles
            .reserve(1 + count * SORTED_SMOKE_PARTICLE_VEC4S);
        pool.gpu_particles.push([0.0; 4]);

        let mut active_count = 0usize;
        let mut bounds_min = Vec3::splat(f32::INFINITY);
        let mut bounds_max = Vec3::splat(f32::NEG_INFINITY);
        for &(_, _, p_idx) in entries.iter().take(count) {
            let p = &pool.particles[p_idx];
            let half = p.current_size() * 0.5;
            if !half.is_finite() || half <= 1e-4 {
                continue;
            }
            let color = p.current_color();
            if color[3] < 0.004 {
                continue;
            }
            let half_vec = Vec3::splat(half);
            bounds_min = bounds_min.min(p.pos - half_vec);
            bounds_max = bounds_max.max(p.pos + half_vec);
            let center = p.pos.to_array();
            pool.gpu_particles
                .push([center[0], center[1], center[2], half]);
            pool.gpu_particles
                .push([p.current_roll(), p.current_frame(), p.soft_fade_dist, 0.0]);
            pool.gpu_particles.push(color);
            active_count += 1;
        }

        if active_count == 0 {
            if bucket.visible {
                bucket.visible = false;
                if let Ok((mut vis, _)) = vis_query.get_mut(bucket.entity) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            continue;
        }

        pool.gpu_particles[0][0] = active_count as f32;

        // Grow the static quad mesh and storage buffer high-water mark only on capacity increases
        // (at most 6 doublings from 64 -> 4096 over a session); steady frames never touch `Mesh`.
        if active_count > bucket.quad_capacity {
            bucket.quad_capacity = next_smoke_quad_capacity(bucket.quad_capacity, active_count);
            bucket.gpu_capacity_bytes = smoke_buffer_capacity_bytes(bucket.quad_capacity);
            if let Some(meshes) = meshes.as_deref_mut() {
                let _ = meshes.insert(&bucket.mesh, build_static_quad_mesh(bucket.quad_capacity));
            }
        }

        if let Some(mut buf) = buffers.get_mut(&bucket.buffer) {
            upload_sorted_smoke_particles(&mut buf, &pool.gpu_particles, bucket.gpu_capacity_bytes);
        }

        // Keep the world-space `Aabb` tightly enclosing all active puffs so GPU Hi-Z occlusion
        // culling (`.egw` worlds) tests the live smoke volume instead of the dummy static quad
        // mesh bounds at the world origin (`mesh_preprocess.wesl` runs `OCCLUSION_CULLING` even
        // when `NoFrustumCulling` is set).
        let live_aabb = Aabb::from_min_max(bounds_min, bounds_max);
        if let Ok((mut vis, aabb)) = vis_query.get_mut(bucket.entity) {
            if let Some(mut aabb) = aabb {
                aabb.set_if_neq(live_aabb);
            }
            if !bucket.visible {
                bucket.visible = true;
                vis.set_if_neq(Visibility::Inherited);
            }
        } else if !bucket.visible {
            bucket.visible = true;
        }
    }
}

fn sample_f32_gradient(keys: &[(f32, f32)], t: f32) -> f32 {
    if keys.is_empty() {
        return 0.0;
    }
    if t <= keys[0].0 {
        return keys[0].1;
    }
    for pair in keys.windows(2) {
        let (t0, v0) = pair[0];
        let (t1, v1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1e-6);
            let u = ((t - t0) / span).clamp(0.0, 1.0);
            return v0 + (v1 - v0) * u;
        }
    }
    keys[keys.len() - 1].1
}

fn sample_vec4_gradient(keys: &[(f32, [f32; 4])], t: f32) -> Vec4 {
    if keys.is_empty() {
        return Vec4::ONE;
    }
    if t <= keys[0].0 {
        return Vec4::from_array(keys[0].1);
    }
    for pair in keys.windows(2) {
        let (t0, v0) = pair[0];
        let (t1, v1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1e-6);
            let u = ((t - t0) / span).clamp(0.0, 1.0);
            return Vec4::from_array(v0).lerp(Vec4::from_array(v1), u);
        }
    }
    Vec4::from_array(keys[keys.len() - 1].1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfx::particles::{SmokeKind, VfxQuality};
    use crate::vfx::smoke::smoke_fairness_spec;

    #[test]
    fn back_to_front_sort_orders_farther_puffs_first_and_breaks_ties_deterministically() {
        let mut pool = SortedSmokePool::default();
        let make = |id: u64, z: f32| SmokeParticle {
            spawn_id: id,
            atlas: SmokeAtlas::Cloud,
            kind: SortedSmokeEmitterKind::PyroSmoke,
            emitter: None,
            pos: Vec3::new(0.0, 0.0, z),
            vel: Vec3::ZERO,
            accel: Vec3::ZERO,
            drag: 0.0,
            drag_first: false,
            age: 1.0,
            lifetime: 5.0,
            start_size: 20.0,
            end_size: 100.0,
            scale: 1.0,
            roll_phase: 0.0,
            spin_rate: 0.0,
            spin_start_age: 0.0,
            frame_offset: 0.0,
            base_color: Vec4::ONE,
            light_rgb: Vec3::ONE,
            fade_start: 0.0,
            soft_fade_dist: 24.0,
        };
        // Camera at origin looking toward -Z: z = -300 is farthest, z = -50 is nearest.
        pool.push_particle(make(10, -50.0));
        pool.push_particle(make(20, -300.0));
        pool.push_particle(make(5, -150.0));
        pool.push_particle(make(2, -150.0));

        let cam_pos = Vec3::ZERO;
        let cam_fwd = Vec3::NEG_Z;
        let mut entries: Vec<(f32, u64, usize)> = pool
            .particles
            .iter()
            .enumerate()
            .map(|(i, p)| ((p.pos - cam_pos).dot(cam_fwd), p.spawn_id, i))
            .collect();
        entries.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let ordered_ids: Vec<u64> = entries.iter().map(|e| e.1).collect();
        assert_eq!(ordered_ids, vec![20, 2, 5, 10]);
    }

    #[test]
    fn tactical_covert_smoke_is_never_starved_at_global_particle_cap() {
        let mut pool = SortedSmokePool::default();
        let deco = SortedSmokeEmitter::pyro_smoke(33.0, Vec4::ONE, 1.0, Vec3::Y * 40.0, 1.0);
        let covert = SortedSmokeEmitter::covert_smoke(smoke_fairness_spec(
            VfxQuality::Ultra,
            SmokeKind::CovertSmoke,
        ));
        let gtf = GlobalTransform::IDENTITY;
        for _ in 0..(MAX_SORTED_SMOKE_PARTICLES + 128) {
            pool.spawn_from_emitter(Entity::PLACEHOLDER, &deco, &gtf);
        }
        assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES);
        for _ in 0..32 {
            pool.spawn_from_emitter(Entity::PLACEHOLDER, &covert, &gtf);
        }
        assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES);
        let tactical_count = pool
            .particles()
            .iter()
            .filter(|p| p.kind.is_tactical())
            .count();
        assert_eq!(tactical_count, 32);
    }

    #[test]
    fn seeded_sorted_smoke_simulation_is_bit_identical_across_runs() {
        let run = || {
            let mut app = App::new();
            app.init_resource::<Time>()
                .init_resource::<SortedSmokePool>()
                .insert_resource(PresentationClock::fixed_step(0, 16, Some(42)))
                .add_systems(Update, simulate_sorted_smoke_system);
            app.world_mut().spawn((
                SortedSmokeEmitter::pyro_smoke(
                    33.0,
                    Vec4::new(0.214, 0.214, 1.0, 0.5),
                    1.0,
                    Vec3::new(18.0, 42.0, 6.0),
                    1.0,
                ),
                Transform::from_xyz(10.0, 20.0, 30.0),
                GlobalTransform::from(Transform::from_xyz(10.0, 20.0, 30.0)),
            ));
            for _ in 0..20 {
                app.world_mut()
                    .resource_mut::<PresentationClock>()
                    .tick_frame();
                app.update();
            }
            app.world()
                .resource::<SortedSmokePool>()
                .particles()
                .iter()
                .map(|p| {
                    (
                        p.spawn_id,
                        p.pos,
                        p.current_size(),
                        p.current_color(),
                        p.current_frame(),
                    )
                })
                .collect::<Vec<_>>()
        };

        let a = run();
        let b = run();
        assert!(!a.is_empty());
        assert_eq!(a, b);
    }

    #[test]
    fn fifo_eviction_preserves_oldest_first_and_tactical_priority_across_expiry() {
        let make = |id: u64, kind: SortedSmokeEmitterKind| SmokeParticle {
            spawn_id: id,
            atlas: kind.atlas(),
            kind,
            emitter: None,
            pos: Vec3::ZERO,
            vel: Vec3::ZERO,
            accel: Vec3::ZERO,
            drag: 0.0,
            drag_first: false,
            age: 0.0,
            lifetime: 5.0,
            start_size: 20.0,
            end_size: 40.0,
            scale: 1.0,
            roll_phase: 0.0,
            spin_rate: 0.0,
            spin_start_age: 0.0,
            frame_offset: 0.0,
            base_color: Vec4::ONE,
            light_rgb: Vec3::ONE,
            fade_start: 0.0,
            soft_fade_dist: 24.0,
        };
        let covert = SortedSmokeEmitterKind::CovertSmoke {
            soft_edge_fade: true,
            particle_size: 64.0,
            core_opacity: 0.9,
        };

        let mut pool = SortedSmokePool::default();
        for id in 0..MAX_SORTED_SMOKE_PARTICLES as u64 {
            pool.push_particle(make(id, SortedSmokeEmitterKind::PyroSmoke));
        }
        // Expire two mid-array entries via O(1) swap-remove, then refill and overflow by 2.
        pool.swap_remove_particle(0);
        pool.swap_remove_particle(5);
        assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES - 2);
        let base = MAX_SORTED_SMOKE_PARTICLES as u64;
        for id in base..(base + 4) {
            pool.push_particle(make(id, SortedSmokeEmitterKind::PyroSmoke));
        }
        assert_eq!(pool.len(), MAX_SORTED_SMOKE_PARTICLES);
        // Oldest surviving decorative IDs after removing 0 and 5 were 1 and 2; overflowing by 2
        // must evict exactly 1 and 2.
        assert!(!pool.particles().iter().any(|p| p.spawn_id == 1));
        assert!(!pool.particles().iter().any(|p| p.spawn_id == 2));
        assert!(pool.particles().iter().any(|p| p.spawn_id == 3));

        // Fill the entire pool with tactical smoke: decorative pushes are dropped, while a new
        // tactical push evicts only the oldest tactical particle.
        pool.clear();
        for id in 0..MAX_SORTED_SMOKE_PARTICLES as u64 {
            pool.push_particle(make(id, covert));
        }
        pool.push_particle(make(99_999, SortedSmokeEmitterKind::PyroSmoke));
        assert!(pool.particles().iter().all(|p| p.kind.is_tactical()));
        assert!(!pool.particles().iter().any(|p| p.spawn_id == 99_999));

        pool.push_particle(make(100_000, covert));
        assert!(!pool.particles().iter().any(|p| p.spawn_id == 0));
        assert!(pool.particles().iter().any(|p| p.spawn_id == 1));
        assert!(pool.particles().iter().any(|p| p.spawn_id == 100_000));
    }

    #[test]
    fn static_quad_mesh_and_storage_buffer_avoid_per_frame_mesh_reuploads() {
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<ShaderBuffer>>()
            .init_resource::<Assets<SortedSmokeMaterial>>()
            .init_resource::<SortedSmokePool>()
            .init_resource::<SortedSmokeRenderer>()
            .add_systems(Update, build_sorted_smoke_meshes_system);

        let initial_cap = INITIAL_SMOKE_QUAD_CAPACITY;
        let initial_bytes = smoke_buffer_capacity_bytes(initial_cap);
        let mesh_handle = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(build_static_quad_mesh(initial_cap));
        let buf_handle = app
            .world_mut()
            .resource_mut::<Assets<ShaderBuffer>>()
            .add(build_smoke_storage_buffer(initial_cap));
        let mat_handle = app
            .world_mut()
            .resource_mut::<Assets<SortedSmokeMaterial>>()
            .add(SortedSmokeMaterial {
                params: SortedSmokeUniform {
                    grid: Vec4::new(8.0, 8.0, 64.0, 1.0),
                    soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
                },
                atlas: None,
                scene_depth: None,
                particles: buf_handle.clone(),
            });
        let bucket_ent = app.world_mut().spawn(Visibility::Hidden).id();
        app.world_mut()
            .resource_mut::<SortedSmokeRenderer>()
            .buckets[SmokeAtlas::Cloud.index()] = Some(AtlasRenderBucket {
            entity: bucket_ent,
            mesh: mesh_handle.clone(),
            buffer: buf_handle.clone(),
            material: mat_handle.clone(),
            quad_capacity: initial_cap,
            gpu_capacity_bytes: initial_bytes,
            visible: false,
        });

        let make_puff = |id: u64, z: f32| SmokeParticle {
            spawn_id: id,
            atlas: SmokeAtlas::Cloud,
            kind: SortedSmokeEmitterKind::PyroSmoke,
            emitter: None,
            pos: Vec3::new(0.0, 0.0, z),
            vel: Vec3::ZERO,
            accel: Vec3::ZERO,
            drag: 0.0,
            drag_first: false,
            age: 1.0,
            lifetime: 5.0,
            start_size: 20.0,
            end_size: 40.0,
            scale: 1.0,
            roll_phase: 0.25,
            spin_rate: 0.0,
            spin_start_age: 0.0,
            frame_offset: 0.0,
            base_color: Vec4::ONE,
            light_rgb: Vec3::ONE,
            fade_start: 0.0,
            soft_fade_dist: 24.0,
        };
        {
            let mut pool = app.world_mut().resource_mut::<SortedSmokePool>();
            pool.push_particle(make_puff(1, -50.0));
            pool.push_particle(make_puff(2, -250.0));
        }

        let mesh_ticks_before = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("mesh ticks")
            .changed;
        let mat_ticks_before = app
            .world()
            .get_resource_change_ticks::<Assets<SortedSmokeMaterial>>()
            .expect("mat ticks")
            .changed;

        // Steady-state update within initial capacity must NOT mutate Mesh or Material assets.
        app.update();
        let mesh_ticks_after = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("mesh ticks")
            .changed;
        let mat_ticks_after = app
            .world()
            .get_resource_change_ticks::<Assets<SortedSmokeMaterial>>()
            .expect("mat ticks")
            .changed;
        assert_eq!(
            mesh_ticks_before, mesh_ticks_after,
            "steady smoke frames must never mutate the static quad mesh"
        );
        assert_eq!(
            mat_ticks_before, mat_ticks_after,
            "steady smoke frames must never mutate the material bind group"
        );

        let buf = app
            .world()
            .resource::<Assets<ShaderBuffer>>()
            .get(&buf_handle)
            .expect("storage buffer");
        assert_eq!(buf.buffer_size(), initial_bytes);
        let packed = buf.cast_slice::<[f32; 4]>().expect("packed vec4 slice");
        // Header + 2 particles * 3 vec4s = 7 vec4s (112 bytes uploaded, not full capacity).
        assert_eq!(packed.len(), 1 + 2 * SORTED_SMOKE_PARTICLE_VEC4S);
        assert_eq!(packed[0][0], 2.0);
        // Back-to-front order: z = -250 (farther) precedes z = -50 (nearer).
        assert_eq!(packed[1][2], -250.0);
        assert_eq!(packed[4][2], -50.0);

        // Static mesh uses compact U16 indices.
        let mesh = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .expect("static mesh");
        assert!(matches!(mesh.indices(), Some(Indices::U16(idx)) if idx.len() == initial_cap * 6));

        // Exceeding initial_cap grows the static mesh & storage buffer once to the next power of 2.
        {
            let mut pool = app.world_mut().resource_mut::<SortedSmokePool>();
            for id in 3..=(initial_cap as u64 + 5) {
                pool.push_particle(make_puff(id, -100.0 - id as f32));
            }
        }
        app.update();
        let grown_cap = initial_cap * 2;
        let mesh_grown = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle)
            .expect("grown static mesh");
        assert_eq!(mesh_grown.count_vertices(), grown_cap * 4);
        let buf_grown = app
            .world()
            .resource::<Assets<ShaderBuffer>>()
            .get(&buf_handle)
            .expect("grown storage buffer");
        assert_eq!(
            buf_grown.buffer_size(),
            smoke_buffer_capacity_bytes(grown_cap)
        );
    }

    #[test]
    fn emitter_light_rgb_updates_are_batched_per_emitter_and_propagate_on_change() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<SortedSmokePool>()
            .insert_resource(PresentationClock::fixed_step(0, 16, Some(7)))
            .add_systems(Update, simulate_sorted_smoke_system);

        let mut em = SortedSmokeEmitter::smoke_puff_burst(4, Vec4::ONE, 24.0, Vec3::Y * 10.0, 2.0);
        em.light_rgb = Vec3::new(0.4, 0.5, 0.6);
        let emitter_ent = app
            .world_mut()
            .spawn((em, Transform::IDENTITY, GlobalTransform::IDENTITY))
            .id();

        // Frame 1 spawns 4 puffs carrying the emitter's initial light_rgb.
        app.world_mut()
            .resource_mut::<PresentationClock>()
            .tick_frame();
        app.update();
        {
            let pool = app.world().resource::<SortedSmokePool>();
            assert_eq!(pool.len(), 4);
            assert!(
                pool.particles()
                    .iter()
                    .all(|p| p.light_rgb == Vec3::new(0.4, 0.5, 0.6))
            );
        }

        // Frame 2 with unchanged light_rgb leaves `changed_emitter_lights` empty (zero per-particle
        // light sync lookups).
        app.world_mut()
            .resource_mut::<PresentationClock>()
            .tick_frame();
        app.update();
        assert!(
            app.world()
                .resource::<SortedSmokePool>()
                .changed_emitter_lights
                .is_empty()
        );

        // Frame 3 mutates emitter light_rgb (e.g. nearby combat flash) and verifies propagation.
        let flash = Vec3::new(1.5, 0.9, 0.3);
        app.world_mut()
            .entity_mut(emitter_ent)
            .get_mut::<SortedSmokeEmitter>()
            .expect("emitter")
            .light_rgb = flash;
        app.world_mut()
            .resource_mut::<PresentationClock>()
            .tick_frame();
        app.update();
        let pool = app.world().resource::<SortedSmokePool>();
        assert_eq!(pool.changed_emitter_lights.len(), 1);
        assert!(pool.particles().iter().all(|p| p.light_rgb == flash));
    }
}
