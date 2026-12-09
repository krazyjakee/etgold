//! Emitter presets, atlas buckets, and per-particle evaluation curves for sorted smoke.

use bevy::prelude::*;

use crate::vfx::smoke::{
    BURNING_TANK_CORE_OPACITY, SMOKE_GREY, SMOKEBOMB_GROWTH_PER_UNIT, SMOKEBOMB_SMOKE_VELOCITY,
    SMOKEBOMB_START_SIZE, SmokeFairnessSpec,
};
use crate::vfx::soft_particles::{COVERT_SMOKE_SOFT_FADE_DISTANCE, SOFT_PARTICLE_FADE_DISTANCE};
use crate::vfx::sprites::VfxSpriteKind;

/// Flipbook atlas bucket drawn in a single back-to-front sorted batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SmokeAtlas {
    /// Embedded CC0 `Cloud01` 8x8 volumetric cloud flipbook.
    Cloud,
    /// Embedded CC0 `WispySmoke01` 8x8 wispy swirling smoke flipbook.
    Wispy,
    /// Embedded CC0 `Explosion02HD` 5x5 chronological fireball-to-soot detonation flipbook.
    Explosion,
    /// Embedded CC0 `FireBall01` 8x8 roaring flame flipbook.
    Flame,
}

impl SmokeAtlas {
    /// All active sorted billboard atlas buckets.
    pub const ALL: [Self; 4] = [Self::Cloud, Self::Wispy, Self::Explosion, Self::Flame];

    #[must_use]
    pub const fn sprite_kind(self) -> VfxSpriteKind {
        match self {
            Self::Cloud => VfxSpriteKind::SmokePuff,
            Self::Wispy => VfxSpriteKind::SmokeWispy,
            Self::Explosion => VfxSpriteKind::ExplosionFire,
            Self::Flame => VfxSpriteKind::FlameFire,
        }
    }

    #[must_use]
    pub const fn grid(self) -> UVec2 {
        match self {
            Self::Cloud | Self::Wispy | Self::Flame => UVec2::new(8, 8),
            Self::Explosion => UVec2::new(5, 5),
        }
    }

    #[must_use]
    pub const fn is_looping(self) -> bool {
        !matches!(self, Self::Explosion)
    }

    #[must_use]
    pub const fn frame_count(self) -> f32 {
        let g = self.grid();
        (g.x * g.y) as f32
    }

    #[must_use]
    pub(super) const fn index(self) -> usize {
        match self {
            Self::Cloud => 0,
            Self::Wispy => 1,
            Self::Explosion => 2,
            Self::Flame => 3,
        }
    }
}

/// Lifetime evaluation curves for one data-driven staged explosion / blast particle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StagedParticleCurve {
    /// Intermediate world-space diameter reached at normalized age `mid_t`.
    pub mid_size: f32,
    /// Normalized age (`0..1`) of `mid_size`.
    pub mid_t: f32,
    /// Starting flipbook frame index (`0.0..frame_count`).
    pub frame_start: f32,
    /// Ending flipbook frame index (`0.0..frame_count`).
    pub frame_end: f32,
    /// 4-stop linear RGBA gradient (HDR RGB > 1.0 supported for incandescent fire).
    pub color_keys: [(f32, [f32; 4]); 4],
    /// Normalized age at which scene lighting begins blending in (`0.0` = always lit, `>1.0` = pure
    /// emissive).
    pub lit_start_t: f32,
    /// Normalized age at which scene lighting reaches full `lit_max` influence.
    pub lit_end_t: f32,
    /// Maximum scene-lighting influence (`0.0` = unlit emissive, `1.0` = full scene light).
    pub lit_max: f32,
}

/// One pre-choreographed particle spawned by [`SortedSmokeEmitterKind::StagedBurst`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StagedParticleSpec {
    pub atlas: SmokeAtlas,
    /// Birth delay in seconds after the detonation event (negative initial age).
    pub delay_sec: f32,
    /// World-space spawn position (Bevy Y-up).
    pub pos: Vec3,
    /// Initial velocity (Bevy Y-up units/s).
    pub vel: Vec3,
    /// Constant acceleration (gravity or buoyancy, units/s²).
    pub accel: Vec3,
    /// Linear velocity drag (`1/s`).
    pub drag: f32,
    /// Apply drag before acceleration each step.
    pub drag_first: bool,
    /// Active visible lifetime in seconds (excluding `delay_sec`).
    pub lifetime: f32,
    pub start_size: f32,
    pub end_size: f32,
    /// Initial vertical billboard aspect ratio (`1.0` = square, `>1.0` = elongated spear/plume).
    pub stretch: f32,
    /// Final vertical billboard aspect ratio at end of life (e.g. `1.0` as an erupting plume
    /// relaxes into a billowing cloud).
    pub end_stretch: f32,
    /// Optional fixed world-space unit axis to align the billboard's stretched `+Y` axis along
    /// (`Vec3::ZERO` uses free camera-aligned `roll_phase + spin_rate * age`).
    pub align_dir: Vec3,
    pub roll_phase: f32,
    pub spin_rate: f32,
    /// Per-particle soft scene-depth fade distance (Quake units).
    pub soft_fade_dist: f32,
    pub curve: StagedParticleCurve,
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
    /// Lingering explosion blast smoke.
    BlastSmoke,
    /// Short-lived tinted smoke puff (`CG_SmokePuff`, debris dust).
    SmokePuff,
    /// Data-driven multi-layer staged explosion burst (fireballs, dirt spears, dust skirt, smoke).
    StagedBurst,
}

impl SortedSmokeEmitterKind {
    /// Atlas used by this smoke emitter kind.
    #[must_use]
    pub const fn atlas(self) -> SmokeAtlas {
        match self {
            Self::BurningTank | Self::RocketTrail | Self::PyroSmoke => SmokeAtlas::Wispy,
            Self::CovertSmoke { .. }
            | Self::Smoker
            | Self::SmokeColumn
            | Self::BlastSmoke
            | Self::SmokePuff
            | Self::StagedBurst => SmokeAtlas::Cloud,
        }
    }

    /// Whether this kind is gameplay-critical tactical occlusion smoke (never starved at pool cap).
    #[must_use]
    pub const fn is_tactical(self) -> bool {
        matches!(self, Self::CovertSmoke { .. })
    }
}

/// Component attached to smoke emitter entities (continuous plumes, entity trails, or one-shot
/// bursts) simulated and depth-sorted by [`super::SortedSmokePool`].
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
    /// One-shot staged particle payload for [`SortedSmokeEmitterKind::StagedBurst`] (consumed on
    /// the next simulation tick).
    pub staged: Vec<StagedParticleSpec>,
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
            staged: Vec::new(),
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
            staged: Vec::new(),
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
            staged: Vec::new(),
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
            staged: Vec::new(),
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
            staged: Vec::new(),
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
            staged: Vec::new(),
        }
    }

    /// Creates a one-shot lingering blast smoke burst.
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
            staged: Vec::new(),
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
            staged: Vec::new(),
        }
    }

    /// Creates a one-shot data-driven staged explosion burst whose particles are emitted into
    /// [`super::SortedSmokePool`] on the next simulation tick.
    #[must_use]
    pub fn staged_burst(staged: Vec<StagedParticleSpec>) -> Self {
        Self {
            kind: SortedSmokeEmitterKind::StagedBurst,
            active: true,
            rate: 0.0,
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
            // One-shot staged bursts must emit on their spawn frame before `VisibilityPropagate`
            // marks newly spawned `Visibility::Inherited` entities visible.
            simulate_when_culled: true,
            staged,
        }
    }
}

/// One simulated smoke puff inside [`super::SortedSmokePool`].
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
    /// Initial vertical billboard aspect ratio (`1.0` = square, `>1.0` = elongated spear/plume).
    pub stretch: f32,
    /// Final vertical billboard aspect ratio at end of life.
    pub end_stretch: f32,
    /// Fixed world-space axis for stretched billboard alignment (`Vec3::ZERO` = free roll).
    pub align_dir: Vec3,
    /// Optional data-driven evaluation curves (`SortedSmokeEmitterKind::StagedBurst`).
    pub staged: Option<StagedParticleCurve>,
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
            SortedSmokeEmitterKind::CovertSmoke { .. } => {
                // W:ET `CG_SmokeSpritePhysics`: `size = 16 + 1.25 * dist` (`dist = 78 u/s * age`),
                // scaled by `self.scale` to match `smokepuff.tga`'s visible radius on `Cloud01`.
                let dist = self.age.max(0.0) * SMOKEBOMB_SMOKE_VELOCITY;
                (SMOKEBOMB_START_SIZE + SMOKEBOMB_GROWTH_PER_UNIT * dist) * self.scale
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
            SortedSmokeEmitterKind::StagedBurst => {
                if let Some(c) = self.staged {
                    let keys = [
                        (0.0, self.start_size),
                        (c.mid_t.clamp(0.02, 0.98), c.mid_size),
                        (1.0, self.end_size),
                    ];
                    sample_f32_gradient(&keys, t)
                } else {
                    self.start_size + (self.end_size - self.start_size) * t
                }
            }
        }
    }

    /// Evaluates current billboard vertical aspect ratio (smoothly relaxes from `stretch` to
    /// `end_stretch` over normalized lifetime).
    #[must_use]
    pub fn current_stretch(&self) -> f32 {
        let t = self.normalized_age();
        let s = t * t * (3.0 - 2.0 * t);
        self.stretch + (self.end_stretch - self.stretch) * s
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
                    (0.08, [1.0, 1.0, 1.0, 0.62]),
                    (0.45, [1.0, 1.0, 1.0, 0.38]),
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
                            0.05,
                            [
                                SMOKE_GREY + 0.02,
                                SMOKE_GREY + 0.02,
                                SMOKE_GREY + 0.03,
                                core_opacity,
                            ],
                        ),
                        // W:ET `CG_AddSmokeSprites`: full opacity through 80% of travel distance,
                        // then linear fadeout over the outer 20% (`dist in 0.8..1.0 * radius*0.5`).
                        (
                            0.80,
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
                            0.05,
                            [
                                SMOKE_GREY + 0.01,
                                SMOKE_GREY + 0.01,
                                SMOKE_GREY + 0.02,
                                core_opacity,
                            ],
                        ),
                        (
                            0.80,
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
                // Bright unlit HDR incandescent rocket-motor exhaust at the tail (`t = 0..0.10`),
                // cooling smoothly into scene-lit dark grey exhaust smoke (`CG_RocketTrail`).
                let keys = [
                    (0.0, [2.6, 1.3, 0.32, 0.92]),
                    (0.05, [1.55, 0.58, 0.14, 0.82]),
                    (0.14, [0.34, 0.25, 0.20, 0.72]),
                    (0.28, [0.22, 0.21, 0.20, 0.64]),
                    (1.0, [0.30, 0.29, 0.28, 0.0]),
                ];
                let raw = sample_vec4_gradient(&keys, t);
                let lit_mix = ((t - 0.04) / 0.12).clamp(0.0, 1.0);
                let shade = Vec3::ONE.lerp(lit.truncate(), lit_mix);
                Vec4::new(raw.x * shade.x, raw.y * shade.y, raw.z * shade.z, raw.w)
            }
            SortedSmokeEmitterKind::BlastSmoke => {
                let keys = [
                    (0.0, [0.14, 0.12, 0.11, 0.0]),
                    (0.10, [0.10, 0.095, 0.092, 0.78]),
                    (0.45, [0.13, 0.125, 0.12, 0.62]),
                    (0.80, [0.18, 0.175, 0.17, 0.36]),
                    (1.0, [0.22, 0.215, 0.21, 0.0]),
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
            SortedSmokeEmitterKind::StagedBurst => {
                if let Some(c) = self.staged {
                    let base = sample_vec4_gradient(&c.color_keys, t);
                    let lit_blend = if c.lit_max <= 0.0 || t <= c.lit_start_t {
                        0.0
                    } else if t >= c.lit_end_t {
                        c.lit_max
                    } else {
                        let span = (c.lit_end_t - c.lit_start_t).max(1e-4);
                        c.lit_max * ((t - c.lit_start_t) / span).clamp(0.0, 1.0)
                    };
                    let lrgb = Vec3::ONE.lerp(self.light_rgb, lit_blend);
                    Vec4::new(base.x * lrgb.x, base.y * lrgb.y, base.z * lrgb.z, base.w)
                } else {
                    self.base_color * lit
                }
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
        if let Some(c) = self.staged {
            let f = c.frame_start + (c.frame_end - c.frame_start) * t;
            if self.atlas.is_looping() {
                f.rem_euclid(count)
            } else {
                f.clamp(0.0, (count - 1.0).max(0.0))
            }
        } else if self.atlas.is_looping() {
            (self.frame_offset + t * count) % count
        } else {
            (t * (count - 1.0).max(0.0)).clamp(0.0, (count - 1.0).max(0.0))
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
