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

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::visibility::NoFrustumCulling;
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology, VertexAttributeValues};
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
};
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

/// Maximum particles a single continuous emitter can emit in one frame (guards dt spikes).
const MAX_EMIT_PER_FRAME: u32 = 32;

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
    /// Scratch vertex buffers reused across frames.
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs_a: Vec<[f32; 2]>,
    uvs_b: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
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

/// Persistent mesh + material + entity handle for one [`SmokeAtlas`] draw batch.
#[derive(Debug, Clone)]
struct AtlasRenderBucket {
    entity: Entity,
    mesh: Handle<Mesh>,
    material: Handle<SortedSmokeMaterial>,
    visible: bool,
}

/// Holds the per-atlas mesh entities drawn each frame after back-to-front depth sorting.
#[derive(Resource, Debug, Default)]
pub struct SortedSmokeRenderer {
    buckets: [Option<AtlasRenderBucket>; 2],
}

/// Builds a valid empty-quad placeholder mesh carrying all 5 vertex attributes expected by
/// `sorted_smoke.wgsl` so the GPU pipeline layout stays invariant from startup.
fn build_placeholder_mesh() -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 4]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32; 3]; 4]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0_f32; 2]; 4]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, vec![[0.0_f32; 2]; 4]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[0.0_f32; 4]; 4]);
    mesh.insert_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]));
    mesh
}

/// `Startup` (after `init_vfx_presets`): spawns the persistent per-atlas billboard mesh entities.
pub fn init_sorted_smoke_renderer_system(
    mut commands: Commands,
    presets: Option<Res<VfxEffectPresets>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    mut materials: Option<ResMut<Assets<SortedSmokeMaterial>>>,
    mut renderer: ResMut<SortedSmokeRenderer>,
) {
    let (Some(presets), Some(meshes), Some(materials)) = (
        presets.as_deref(),
        meshes.as_deref_mut(),
        materials.as_deref_mut(),
    ) else {
        return;
    };

    for atlas in SmokeAtlas::ALL {
        let grid = atlas.grid();
        let mesh = meshes.add(build_placeholder_mesh());
        let material = materials.add(SortedSmokeMaterial {
            params: SortedSmokeUniform {
                grid: Vec4::new(grid.x as f32, grid.y as f32, atlas.frame_count(), 1.0),
                soft: Vec4::new(0.0, SOFT_DEPTH_SCALE, 0.0, 0.0),
            },
            atlas: Some(presets.sprites.handle(atlas.sprite_kind()).clone()),
            scene_depth: None,
        });
        let entity = commands
            .spawn((
                Name::new(format!("SortedSmoke_{atlas:?}")),
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material.clone()),
                Transform::IDENTITY,
                Visibility::Hidden,
                NoFrustumCulling,
                NotShadowCaster,
                NotShadowReceiver,
            ))
            .id();
        renderer.buckets[atlas.index()] = Some(AtlasRenderBucket {
            entity,
            mesh,
            material,
            visible: false,
        });
    }
}

/// `Update` (after `entity_fx`, `handle_spawn_vfx_events`, `tick_smoke_plumes`, and
/// `update_particle_lighting_system`): integrates alive smoke particles, spawns new puffs from
/// active [`SortedSmokeEmitter`]s, and syncs live per-emitter lighting.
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

    // 1. Advance existing particles, pull updated emitter lighting, and reap expired puffs.
    if dt > 0.0 {
        let mut i = 0;
        while i < pool.particles.len() {
            let p = &mut pool.particles[i];
            p.age += dt;
            if p.age >= p.lifetime {
                pool.swap_remove_particle(i);
                continue;
            }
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
            if let Some(emitter_ent) = p.emitter
                && let Ok((_, em, _, _, _)) = emitters.get(emitter_ent)
            {
                p.light_rgb = em.light_rgb;
            }
            i += 1;
        }
    } else {
        for p in &mut pool.particles {
            if let Some(emitter_ent) = p.emitter
                && let Ok((_, em, _, _, _)) = emitters.get(emitter_ent)
            {
                p.light_rgb = em.light_rgb;
            }
        }
    }

    // 2. Spawn new particles from active emitters in deterministic order when seeded.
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
            for _ in 0..count {
                pool.spawn_from_emitter(entity, &em_snapshot, &world_gtf);
            }
        }
    }
}

/// `PostUpdate` (after camera transform propagation and `sync_soft_particle_depth_system`):
/// sorts all active smoke particles back-to-front along the main camera's view-Z axis, rebuilds
/// the per-atlas billboard mesh vertex buffers, and synchronizes `SoftParticleDepth::image`.
#[allow(clippy::type_complexity)]
pub fn build_sorted_smoke_meshes_system(
    mut pool: ResMut<SortedSmokePool>,
    mut renderer: ResMut<SortedSmokeRenderer>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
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
    mut vis_query: Query<&mut Visibility>,
) {
    let (Some(meshes), Some(materials)) = (meshes.as_deref_mut(), materials.as_deref_mut()) else {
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
        let needs_mat_update = materials.get(&bucket.material).is_some_and(|mat| {
            mat.scene_depth != depth_img || (mat.params.soft.x - soft_enabled).abs() > 0.5
        });
        if needs_mat_update && let Some(mut mat) = materials.get_mut(&bucket.material) {
            mat.scene_depth = depth_img.clone();
            mat.params.soft.x = soft_enabled;
        }

        let entries = &mut pool.sort_scratch[atlas.index()];
        if entries.is_empty() {
            if bucket.visible {
                bucket.visible = false;
                if let Ok(mut vis) = vis_query.get_mut(bucket.entity) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            continue;
        }

        // Strict back-to-front painter's order (largest view-Z first; older `spawn_id` first on
        // ties).
        entries.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let count = entries.len();
        pool.positions.clear();
        pool.normals.clear();
        pool.uvs_a.clear();
        pool.uvs_b.clear();
        pool.colors.clear();
        pool.indices.clear();
        pool.positions.reserve(count * 4);
        pool.normals.reserve(count * 4);
        pool.uvs_a.reserve(count * 4);
        pool.uvs_b.reserve(count * 4);
        pool.colors.reserve(count * 4);
        pool.indices.reserve(count * 6);

        for &(_, _, p_idx) in entries.iter() {
            let p = &pool.particles[p_idx];
            let half = p.current_size() * 0.5;
            if !half.is_finite() || half <= 1e-4 {
                continue;
            }
            let color = p.current_color();
            if color[3] < 0.004 {
                continue;
            }
            let center = p.pos.to_array();
            let roll = p.current_roll();
            let uv_b = [p.current_frame(), p.soft_fade_dist];
            let base = pool.positions.len() as u32;

            // CCW camera-facing quad: BL, BR, TR, TL.
            pool.positions.extend_from_slice(&[center; 4]);
            pool.normals.extend_from_slice(&[
                [-half, -half, roll],
                [half, -half, roll],
                [half, half, roll],
                [-half, half, roll],
            ]);
            pool.uvs_a
                .extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
            pool.uvs_b.extend_from_slice(&[uv_b; 4]);
            pool.colors.extend_from_slice(&[color; 4]);
            pool.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }

        if pool.indices.is_empty() {
            if bucket.visible {
                bucket.visible = false;
                if let Ok(mut vis) = vis_query.get_mut(bucket.entity) {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            continue;
        }

        if let Some(mut mesh) = meshes.get_mut(&bucket.mesh) {
            swap_sorted_smoke_mesh_buffers(
                &mut mesh,
                &mut pool.positions,
                &mut pool.normals,
                &mut pool.uvs_a,
                &mut pool.uvs_b,
                &mut pool.colors,
                &mut pool.indices,
            );
        }

        if !bucket.visible {
            bucket.visible = true;
            if let Ok(mut vis) = vis_query.get_mut(bucket.entity) {
                vis.set_if_neq(Visibility::Inherited);
            }
        }
    }
}

/// Transfers populated scratch vertex/index buffers into `mesh` in place via O(1) `Vec` swaps,
/// eliminating per-frame heap clones (~1 MiB/frame) while preserving buffer capacities (#124).
fn swap_sorted_smoke_mesh_buffers(
    mesh: &mut Mesh,
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    uvs_a: &mut Vec<[f32; 2]>,
    uvs_b: &mut Vec<[f32; 2]>,
    colors: &mut Vec<[f32; 4]>,
    indices: &mut Vec<u32>,
) {
    if let Some(VertexAttributeValues::Float32x3(dst)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
    {
        std::mem::swap(dst, positions);
    } else {
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, std::mem::take(positions));
    }
    if let Some(VertexAttributeValues::Float32x3(dst)) = mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
    {
        std::mem::swap(dst, normals);
    } else {
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, std::mem::take(normals));
    }
    if let Some(VertexAttributeValues::Float32x2(dst)) = mesh.attribute_mut(Mesh::ATTRIBUTE_UV_0) {
        std::mem::swap(dst, uvs_a);
    } else {
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, std::mem::take(uvs_a));
    }
    if let Some(VertexAttributeValues::Float32x2(dst)) = mesh.attribute_mut(Mesh::ATTRIBUTE_UV_1) {
        std::mem::swap(dst, uvs_b);
    } else {
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, std::mem::take(uvs_b));
    }
    if let Some(VertexAttributeValues::Float32x4(dst)) = mesh.attribute_mut(Mesh::ATTRIBUTE_COLOR) {
        std::mem::swap(dst, colors);
    } else {
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, std::mem::take(colors));
    }
    if let Some(Indices::U32(dst)) = mesh.indices_mut() {
        std::mem::swap(dst, indices);
    } else {
        mesh.insert_indices(Indices::U32(std::mem::take(indices)));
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
    fn swap_sorted_smoke_mesh_buffers_reuses_allocations_in_place() {
        let mut mesh = build_placeholder_mesh();
        let mut positions = Vec::with_capacity(16);
        let mut normals = Vec::with_capacity(16);
        let mut uvs_a = Vec::with_capacity(16);
        let mut uvs_b = Vec::with_capacity(16);
        let mut colors = Vec::with_capacity(16);
        let mut indices = Vec::with_capacity(24);

        let fill = |n_quads: usize,
                    positions: &mut Vec<[f32; 3]>,
                    normals: &mut Vec<[f32; 3]>,
                    uvs_a: &mut Vec<[f32; 2]>,
                    uvs_b: &mut Vec<[f32; 2]>,
                    colors: &mut Vec<[f32; 4]>,
                    indices: &mut Vec<u32>| {
            positions.clear();
            normals.clear();
            uvs_a.clear();
            uvs_b.clear();
            colors.clear();
            indices.clear();
            for q in 0..n_quads {
                let base = (q * 4) as u32;
                positions.extend_from_slice(&[[q as f32, 0.0, 0.0]; 4]);
                normals.extend_from_slice(&[[1.0, 1.0, 0.0]; 4]);
                uvs_a.extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
                uvs_b.extend_from_slice(&[[0.0, 24.0]; 4]);
                colors.extend_from_slice(&[[1.0; 4]; 4]);
                indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
            }
        };

        // Warm both the mesh and scratch buffers to 4 quads (16 verts / 24 indices).
        for _ in 0..2 {
            fill(
                4,
                &mut positions,
                &mut normals,
                &mut uvs_a,
                &mut uvs_b,
                &mut colors,
                &mut indices,
            );
            swap_sorted_smoke_mesh_buffers(
                &mut mesh,
                &mut positions,
                &mut normals,
                &mut uvs_a,
                &mut uvs_b,
                &mut colors,
                &mut indices,
            );
        }

        let scratch_pos_ptr = positions.as_ptr();
        let scratch_idx_ptr = indices.as_ptr();

        // Steady-state update with 2 quads reuses the warmed buffer pointer with zero allocation.
        fill(
            2,
            &mut positions,
            &mut normals,
            &mut uvs_a,
            &mut uvs_b,
            &mut colors,
            &mut indices,
        );
        swap_sorted_smoke_mesh_buffers(
            &mut mesh,
            &mut positions,
            &mut normals,
            &mut uvs_a,
            &mut uvs_b,
            &mut colors,
            &mut indices,
        );
        assert_eq!(mesh.count_vertices(), 8);
        assert_eq!(mesh.indices().unwrap().len(), 12);
        let Some(VertexAttributeValues::Float32x3(mesh_pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("missing Float32x3 positions");
        };
        assert_eq!(mesh_pos.as_ptr(), scratch_pos_ptr);
        let Some(Indices::U32(mesh_idx)) = mesh.indices() else {
            panic!("missing U32 indices");
        };
        assert_eq!(mesh_idx.as_ptr(), scratch_idx_ptr);
    }
}
