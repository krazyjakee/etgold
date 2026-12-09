//! Tactical Covert Ops smoke and burning-tank smoke plumes with strict
//! cross-quality visibility fairness invariants.

use bevy::prelude::*;
use bevy_hanabi::{EffectMaterial, EffectSpawner};
use etgold_bsp::BspMap;

use crate::render::bsp_loader::PvsCluster;
use crate::render::coords::bevy_to_et_pos;
use crate::render::occlusion::WorldViewOcclusion;
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind};
use crate::vfx::particles::{SmokeKind, VfxEffectPresets, VfxQuality};
use crate::vfx::soft_particles::SoftDepthParticle;
use crate::vfx::sorted_smoke::SortedSmokeEmitter;

/// Concurrent smoke plume cap; spawning past it evicts the oldest plume (ET:Legacy bounds smoke
/// with a fixed `MAX_SMOKESPRITES = 512` sprite pool).
pub const MAX_ACTIVE_SMOKE_PLUMES: usize = 8;

/// Default Covert Ops smoke cloud occlusion radius in id Tech 3 / W:ET world units (used when a
/// plume is spawned without an explicit `effect1Time`-derived radius).
pub const COVERT_SMOKE_DEFAULT_RADIUS: f32 = 160.0;

/// W:ET `SMOKEBOMB_FINALRADIUS` (`g_weapon.c` / `cg_effects.c`): peak `effect1Time` value.
pub const SMOKEBOMB_FINAL_RADIUS: f32 = 640.0;

/// W:ET `CG_AddSmokeSprites` max sprite travel distance at peak (`SMOKEBOMB_FINALRADIUS * 0.5`).
pub const SMOKEBOMB_MAX_TRAVEL_RADIUS: f32 = SMOKEBOMB_FINAL_RADIUS * 0.5;

/// Horizontal occlusion radius as a fraction of wire `effect1Time` (`640 * 0.60 = 384 u`),
/// matching W:ET's visible opaque smoke dome outer radius (`~380–400 u` at `effect1Time = 640`).
pub const SMOKEBOMB_OCCLUSION_RATIO: f32 = 0.60;

/// Ratio of horizontal occlusion radius to W:ET sprite travel radius (`0.60 / 0.50 = 1.20`).
pub const SMOKEBOMB_OCCLUSION_TO_TRAVEL_RATIO: f32 = SMOKEBOMB_OCCLUSION_RATIO / 0.5;

/// Vertical-to-horizontal occlusion ratio for Covert Ops smoke (W:ET flattens `dir[2] *= 0.5`,
/// forming an oblate dome ~0.6× as tall above the `+32 u` emission point as it is wide).
pub const COVERT_SMOKE_VERTICAL_RATIO: f32 = 0.60;

/// W:ET `SMOKEBOMB_SMOKEVELOCITY` (`((640 - 16) / 8)` units/sec = `78.0 u/s`).
pub const SMOKEBOMB_SMOKE_VELOCITY: f32 = (SMOKEBOMB_FINAL_RADIUS - 16.0) / 8.0;

/// W:ET `CG_SpawnSmokeSprite` initial sprite diameter (`16.0 u`).
pub const SMOKEBOMB_START_SIZE: f32 = 16.0;

/// W:ET `CG_SmokeSpritePhysics` billboard diameter growth per unit travelled (`1.25`).
pub const SMOKEBOMB_GROWTH_PER_UNIT: f32 = 1.25;

/// W:ET `CG_SmokeSpritePhysics` minimum travel distance before a solid hit stops rather than kills
/// a newly spawned smoke puff (`24.0 u`).
pub const SMOKEBOMB_MIN_HIT_DIST: f32 = 24.0;

/// Guaranteed identical core visibility opacity for Covert Ops smoke across all
/// [`VfxQuality`] presets (`Ultra`, `Enhanced`, and `Classic`), matching W:ET's `0.8` sprite alpha.
pub const COVERT_SMOKE_CORE_OPACITY: f32 = 0.80;

/// Strictly uniform occlusion radius multiplier for Covert Ops smoke across all presets.
pub const COVERT_SMOKE_RADIUS_RATIO: f32 = 1.0;

/// Ramp-in duration (seconds) for a Covert Ops smoke grenade to reach full screen occlusion.
pub const COVERT_SMOKE_FADE_IN_SEC: f32 = 1.2;

/// Ramp-out duration (seconds) at the end of a Covert Ops smoke plume's lifetime.
pub const COVERT_SMOKE_FADE_OUT_SEC: f32 = 2.0;

/// Covert Ops smoke puff grey. ET:Legacy tints its white `smokePuff` sprites `0.35` grey
/// (`CG_SpawnSmokeSprite`); ETGold's puffs are unlit, so a slightly lighter grey keeps the same
/// mid-grey cloud instead of the old near-white one.
pub const SMOKE_GREY: f32 = 0.5;

/// Default burning tank smoke plume radius in world units.
pub const BURNING_TANK_DEFAULT_RADIUS: f32 = 96.0;

/// Core opacity for dark burning-tank smoke columns.
pub const BURNING_TANK_CORE_OPACITY: f32 = 0.72;

/// Resolved rendering & gameplay-fairness parameters for a smoke plume.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeFairnessSpec {
    /// Multiplier applied to the requested occlusion radius (always `1.0` for `CovertSmoke`).
    pub occlusion_radius_scale: f32,
    /// Core alpha opacity at peak density (strictly identical across quality presets for `CovertSmoke`).
    pub core_opacity: f32,
    /// Whether smooth radial soft-fade is enabled (`true` in Ultra/Enhanced, `false` in Classic).
    pub soft_edge_fade: bool,
    /// Particle emission rate in puffs/sec.
    pub spawn_rate: f32,
    /// Peak billboard world-space diameter per smoke puff.
    pub particle_size: f32,
}

/// Computes the visibility-fair smoke parameters for a given [`VfxQuality`] and [`SmokeKind`].
///
/// For [`SmokeKind::CovertSmoke`], `occlusion_radius_scale` and `core_opacity` are invariant
/// across `Ultra`, `Enhanced`, and `Classic`. In `Classic`, individual puffs are larger with
/// firmer edges so lower particle counts still block the exact same sightline footprint.
#[must_use]
pub const fn smoke_fairness_spec(quality: VfxQuality, kind: SmokeKind) -> SmokeFairnessSpec {
    match kind {
        SmokeKind::CovertSmoke => match quality {
            VfxQuality::Ultra => SmokeFairnessSpec {
                occlusion_radius_scale: COVERT_SMOKE_RADIUS_RATIO,
                core_opacity: COVERT_SMOKE_CORE_OPACITY,
                soft_edge_fade: true,
                spawn_rate: 11.0,
                particle_size: 110.0,
            },
            VfxQuality::Enhanced => SmokeFairnessSpec {
                occlusion_radius_scale: COVERT_SMOKE_RADIUS_RATIO,
                core_opacity: COVERT_SMOKE_CORE_OPACITY,
                soft_edge_fade: true,
                spawn_rate: 10.0,
                particle_size: 114.0,
            },
            VfxQuality::Classic => SmokeFairnessSpec {
                occlusion_radius_scale: COVERT_SMOKE_RADIUS_RATIO,
                core_opacity: COVERT_SMOKE_CORE_OPACITY,
                soft_edge_fade: false,
                spawn_rate: 9.0,
                particle_size: 120.0,
            },
        },
        SmokeKind::BurningTank => match quality {
            VfxQuality::Ultra => SmokeFairnessSpec {
                occlusion_radius_scale: 1.0,
                core_opacity: BURNING_TANK_CORE_OPACITY,
                soft_edge_fade: true,
                spawn_rate: 24.0,
                particle_size: 68.0,
            },
            VfxQuality::Enhanced => SmokeFairnessSpec {
                occlusion_radius_scale: 1.0,
                core_opacity: BURNING_TANK_CORE_OPACITY,
                soft_edge_fade: true,
                spawn_rate: 16.0,
                particle_size: 72.0,
            },
            VfxQuality::Classic => SmokeFairnessSpec {
                occlusion_radius_scale: 1.0,
                core_opacity: BURNING_TANK_CORE_OPACITY,
                soft_edge_fade: false,
                spawn_rate: 10.0,
                particle_size: 82.0,
            },
        },
    }
}

/// Active smoke plume component attached to spawned smoke emitter entities.
#[derive(Component, Debug, Clone, Copy)]
pub struct ActiveSmokePlume {
    pub kind: SmokeKind,
    pub center: Vec3,
    pub occlusion_radius: f32,
    pub core_opacity: f32,
    pub elapsed_sec: f32,
    pub duration_sec: f32,
}

impl ActiveSmokePlume {
    /// Returns the instantaneous visibility opacity in `[0.0, self.core_opacity]`.
    #[must_use]
    pub fn current_opacity(&self) -> f32 {
        if self.duration_sec <= 0.0 || self.elapsed_sec >= self.duration_sec {
            return 0.0;
        }
        let fade_in = (self.elapsed_sec / COVERT_SMOKE_FADE_IN_SEC).clamp(0.0, 1.0);
        let remaining = (self.duration_sec - self.elapsed_sec).max(0.0);
        let fade_out = (remaining / COVERT_SMOKE_FADE_OUT_SEC).clamp(0.0, 1.0);
        self.core_opacity * fade_in.min(fade_out)
    }

    #[inline]
    fn to_occlusion_metric(&self, delta: Vec3) -> Vec3 {
        if self.kind == SmokeKind::CovertSmoke {
            Vec3::new(delta.x, delta.y / COVERT_SMOKE_VERTICAL_RATIO, delta.z)
        } else {
            delta
        }
    }

    /// Returns `true` if `point` lies inside this smoke plume's occlusion volume (oblate dome for
    /// [`SmokeKind::CovertSmoke`], sphere for [`SmokeKind::BurningTank`]).
    #[must_use]
    pub fn occludes_point(&self, point: Vec3) -> bool {
        self.current_opacity() > 0.25
            && self
                .to_occlusion_metric(point - self.center)
                .length_squared()
                <= self.occlusion_radius * self.occlusion_radius
    }

    /// Returns `true` if the line segment `start..=end` (Bevy Y-up) passes through or terminates
    /// inside this smoke plume's occlusion volume.
    #[must_use]
    pub fn occludes_segment(&self, start: Vec3, end: Vec3) -> bool {
        if self.current_opacity() <= 0.25 {
            return false;
        }
        let a = self.to_occlusion_metric(start - self.center);
        let b = self.to_occlusion_metric(end - self.center);
        let seg = b - a;
        let len_sq = seg.length_squared();
        let closest = if len_sq <= 1e-6 {
            a
        } else {
            let t = (-a.dot(seg) / len_sq).clamp(0.0, 1.0);
            a + seg * t
        };
        closest.length_squared() <= self.occlusion_radius * self.occlusion_radius
    }
}

/// Returns `true` if any active smoke plume in `plumes` occludes the sightline from `start` to
/// `end` (both in Bevy Y-up space).
#[must_use]
pub fn smoke_occludes_sightline<'a>(
    plumes: impl IntoIterator<Item = &'a ActiveSmokePlume>,
    start: Vec3,
    end: Vec3,
) -> bool {
    plumes
        .into_iter()
        .any(|plume| plume.occludes_segment(start, end))
}

/// Conservative [`PvsCluster`] for a smoke plume: the clusters of its center and of probe points
/// spanning its occlusion volume (plus the rising column), so the plume is only PVS-culled when
/// no part of it can be seen. Any probe outside the cluster tree (`-1`), or no BSP at all, makes
/// the plume always PVS-visible.
#[must_use]
pub fn smoke_pvs_cluster(
    bsp: Option<&BspMap>,
    pos: Vec3,
    radius: f32,
    kind: SmokeKind,
) -> PvsCluster {
    let Some(bsp) = bsp else {
        return PvsCluster::single(-1);
    };
    let base_radius = match kind {
        SmokeKind::CovertSmoke => COVERT_SMOKE_DEFAULT_RADIUS,
        SmokeKind::BurningTank => BURNING_TANK_DEFAULT_RADIUS,
    };
    let r = if radius > 0.0 { radius } else { base_radius };
    let probes = [
        Vec3::ZERO,
        Vec3::new(r, 0.0, 0.0),
        Vec3::new(-r, 0.0, 0.0),
        Vec3::new(0.0, 0.0, r),
        Vec3::new(0.0, 0.0, -r),
        Vec3::new(0.0, r, 0.0),
        Vec3::new(0.0, 2.0 * r, 0.0),
    ];
    let primary = bsp.point_cluster(bevy_to_et_pos(pos));
    let mut clusters: Vec<i32> = probes
        .iter()
        .map(|offset| bsp.point_cluster(bevy_to_et_pos(pos + *offset)))
        .collect();
    if clusters.iter().any(|&c| c < 0) {
        return PvsCluster::single(-1);
    }
    clusters.sort_unstable();
    clusters.dedup();
    PvsCluster { primary, clusters }
}

/// Spawns a smoke plume entity using the depth-sorted volumetric smoke renderer corresponding to
/// `(quality, kind)`, carrying its precomputed [`PvsCluster`] from spawn so PVS culling never
/// inserts/removes it later. When `depth_material` is present (soft particles active),
/// attaches [`SoftDepthParticle`] while keeping the [`ActiveSmokePlume`] occlusion radius / core
/// opacity strictly identical.
#[allow(clippy::too_many_arguments)]
pub fn spawn_smoke_plume_with(
    commands: &mut Commands,
    _presets: &VfxEffectPresets,
    quality: VfxQuality,
    pos: Vec3,
    radius: f32,
    duration_sec: f32,
    kind: SmokeKind,
    pvs: PvsCluster,
    depth_material: Option<&EffectMaterial>,
) -> Entity {
    let spec = smoke_fairness_spec(quality, kind);
    let base_radius = match kind {
        SmokeKind::CovertSmoke => COVERT_SMOKE_DEFAULT_RADIUS,
        SmokeKind::BurningTank => BURNING_TANK_DEFAULT_RADIUS,
    };
    let effective_radius =
        if radius > 0.0 { radius } else { base_radius } * spec.occlusion_radius_scale;
    let scale = (effective_radius / base_radius).clamp(0.05, 4.0);

    let (lit_kind, emitter) = match kind {
        SmokeKind::CovertSmoke => (
            LitParticleKind::CovertSmoke,
            SortedSmokeEmitter::covert_smoke(spec),
        ),
        SmokeKind::BurningTank => (
            LitParticleKind::BurningTankSmoke,
            SortedSmokeEmitter::burning_tank(spec),
        ),
    };

    let mut ec = commands.spawn((
        emitter,
        LitParticleEmitter::new(lit_kind),
        Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
        Visibility::Inherited,
        ActiveSmokePlume {
            kind,
            center: pos,
            occlusion_radius: effective_radius,
            core_opacity: spec.core_opacity,
            elapsed_sec: 0.0,
            duration_sec: duration_sec.max(0.1),
        },
        pvs,
    ));
    if depth_material.is_some() {
        ec.insert(SoftDepthParticle);
    }
    ec.id()
}

/// Advances active smoke plume lifetimes, halts new particle emission during tail fade-out
/// and while an opaque menu / cinematic hides the world, and despawns expired plumes cleanly.
#[allow(clippy::type_complexity)]
pub fn tick_smoke_plumes(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    occlusion: Option<Res<WorldViewOcclusion>>,
    mut query: Query<(
        Entity,
        &mut ActiveSmokePlume,
        Option<&mut EffectSpawner>,
        Option<&mut SortedSmokeEmitter>,
    )>,
) {
    let dt = crate::vfx::clamp_visual_dt(crate::render::PresentationClock::resolve_delta_secs(
        clock.as_deref(),
        &time,
    ));
    let occluded = occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    for (entity, mut plume, spawner, sorted_smoke) in &mut query {
        plume.elapsed_sec += dt;

        // Stop emitting new puffs near the end so existing puffs dissipate smoothly; the
        // plume's lifetime keeps running while hidden so it resumes in sync with the game.
        let emitting = !occluded
            && plume.elapsed_sec < (plume.duration_sec - COVERT_SMOKE_FADE_OUT_SEC).max(0.0);
        if let Some(mut spawner) = spawner
            && spawner.active != emitting
        {
            spawner.active = emitting;
        }
        if let Some(mut sorted_smoke) = sorted_smoke
            && sorted_smoke.active != emitting
        {
            sorted_smoke.active = emitting;
        }

        if plume.elapsed_sec >= plume.duration_sec + COVERT_SMOKE_FADE_OUT_SEC {
            commands.entity(entity).try_despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_hanabi::SpawnerSettings;

    #[test]
    fn covert_smoke_occlusion_is_identical_between_enhanced_and_classic() {
        let enhanced = smoke_fairness_spec(VfxQuality::Enhanced, SmokeKind::CovertSmoke);
        let classic = smoke_fairness_spec(VfxQuality::Classic, SmokeKind::CovertSmoke);
        let ultra = smoke_fairness_spec(VfxQuality::Ultra, SmokeKind::CovertSmoke);

        assert_eq!(enhanced.core_opacity, COVERT_SMOKE_CORE_OPACITY);
        assert_eq!(classic.core_opacity, COVERT_SMOKE_CORE_OPACITY);
        assert_eq!(ultra.core_opacity, COVERT_SMOKE_CORE_OPACITY);
        assert_eq!(enhanced.occlusion_radius_scale, COVERT_SMOKE_RADIUS_RATIO);
        assert_eq!(classic.occlusion_radius_scale, COVERT_SMOKE_RADIUS_RATIO);
        assert_eq!(ultra.occlusion_radius_scale, COVERT_SMOKE_RADIUS_RATIO);

        let plume = ActiveSmokePlume {
            kind: SmokeKind::CovertSmoke,
            center: Vec3::ZERO,
            occlusion_radius: COVERT_SMOKE_DEFAULT_RADIUS,
            core_opacity: classic.core_opacity,
            elapsed_sec: 4.0,
            duration_sec: 15.0,
        };
        assert!((plume.current_opacity() - COVERT_SMOKE_CORE_OPACITY).abs() < 1e-6);
        assert!(plume.occludes_point(Vec3::new(100.0, 0.0, 0.0)));
        assert!(!plume.occludes_point(Vec3::new(200.0, 0.0, 0.0)));
    }

    #[test]
    fn smoke_sightline_occludes_targets_behind_active_plume_only() {
        let active = ActiveSmokePlume {
            kind: SmokeKind::CovertSmoke,
            center: Vec3::new(0.0, 32.0, -300.0),
            occlusion_radius: 100.0,
            core_opacity: COVERT_SMOKE_CORE_OPACITY,
            elapsed_sec: 3.0,
            duration_sec: 15.0,
        };
        let eye = Vec3::new(0.0, 32.0, 0.0);
        let behind = Vec3::new(0.0, 32.0, -600.0);
        let beside = Vec3::new(260.0, 32.0, -600.0);

        assert!(smoke_occludes_sightline([&active], eye, behind));
        assert!(!smoke_occludes_sightline([&active], eye, beside));

        let dissipated = ActiveSmokePlume {
            elapsed_sec: 16.0,
            ..active
        };
        assert!(!smoke_occludes_sightline([&dissipated], eye, behind));
    }

    #[test]
    fn occluded_world_pauses_smoke_emission_and_resumes_it() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(WorldViewOcclusion::with_occluded(true))
            .add_systems(Update, tick_smoke_plumes);
        let plume = app
            .world_mut()
            .spawn((
                ActiveSmokePlume {
                    kind: SmokeKind::CovertSmoke,
                    center: Vec3::ZERO,
                    occlusion_radius: COVERT_SMOKE_DEFAULT_RADIUS,
                    core_opacity: COVERT_SMOKE_CORE_OPACITY,
                    elapsed_sec: 2.0,
                    duration_sec: 15.0,
                },
                EffectSpawner::new(&SpawnerSettings::rate(10.0.into())),
            ))
            .id();
        let emitting = |app: &App| app.world().get::<EffectSpawner>(plume).unwrap().active;

        app.update();
        assert!(
            !emitting(&app),
            "no new puffs behind an opaque menu / cinematic"
        );

        app.insert_resource(WorldViewOcclusion::with_occluded(false));
        app.update();
        assert!(emitting(&app), "emission resumes once the world is visible");

        // Fade-out still wins once the view is visible.
        app.world_mut()
            .get_mut::<ActiveSmokePlume>(plume)
            .unwrap()
            .elapsed_sec = 14.0;
        app.update();
        assert!(!emitting(&app));
    }

    #[derive(Resource, Default)]
    struct SpawnerWrites(usize);

    fn count_spawner_writes(
        q: Query<(), Changed<EffectSpawner>>,
        mut writes: ResMut<SpawnerWrites>,
    ) {
        writes.0 = q.iter().count();
    }

    #[test]
    fn fading_plume_spawner_is_written_once_and_plume_keeps_pvs_cluster() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<SpawnerWrites>()
            .add_systems(Update, (tick_smoke_plumes, count_spawner_writes).chain());
        let plume = app
            .world_mut()
            .spawn((
                ActiveSmokePlume {
                    kind: SmokeKind::CovertSmoke,
                    center: Vec3::ZERO,
                    occlusion_radius: COVERT_SMOKE_DEFAULT_RADIUS,
                    core_opacity: COVERT_SMOKE_CORE_OPACITY,
                    elapsed_sec: 14.0,
                    duration_sec: 15.0,
                },
                EffectSpawner::new(&SpawnerSettings::rate(10.0.into())),
                smoke_pvs_cluster(None, Vec3::ZERO, 0.0, SmokeKind::CovertSmoke),
            ))
            .id();
        // Frame 1: the spawn itself counts as a change; fade-out turns emission off.
        app.update();
        assert!(!app.world().get::<EffectSpawner>(plume).unwrap().active);
        // Later fade-out frames must not keep re-writing the spawner.
        app.update();
        app.update();
        assert_eq!(app.world().resource::<SpawnerWrites>().0, 0);
        assert_eq!(
            app.world().get::<PvsCluster>(plume),
            Some(&PvsCluster::single(-1)),
            "plumes without a BSP stay unconditionally PVS-visible"
        );
    }

    #[test]
    fn covert_smoke_soft_depth_fade_keeps_sightline_blocking_opacity() {
        use crate::vfx::soft_particles::{
            COVERT_SMOKE_SOFT_FADE_DISTANCE, COVERT_SMOKE_SOFT_MIN_FADE, SoftDepthParams,
            soft_depth_fade,
        };
        assert_eq!(
            SoftDepthParams::COVERT_SMOKE.min_fade,
            COVERT_SMOKE_SOFT_MIN_FADE
        );
        // At exact wall/floor contact (delta == 0) the billboard feathers all the way to 0 so
        // hard intersection seams disappear.
        assert_eq!(
            soft_depth_fade(
                0.0,
                COVERT_SMOKE_SOFT_FADE_DISTANCE,
                COVERT_SMOKE_SOFT_MIN_FADE
            ),
            0.0
        );
        // Once past the short contact fade band, puffs keep 100% of COVERT_SMOKE_CORE_OPACITY.
        assert_eq!(
            soft_depth_fade(
                COVERT_SMOKE_SOFT_FADE_DISTANCE,
                COVERT_SMOKE_SOFT_FADE_DISTANCE,
                COVERT_SMOKE_SOFT_MIN_FADE
            ),
            1.0
        );
        for quality in [VfxQuality::Ultra, VfxQuality::Enhanced, VfxQuality::Classic] {
            let spec = smoke_fairness_spec(quality, SmokeKind::CovertSmoke);
            assert_eq!(spec.core_opacity, COVERT_SMOKE_CORE_OPACITY);
            assert_eq!(spec.occlusion_radius_scale, COVERT_SMOKE_RADIUS_RATIO);
            // Only puffs within the short contact band of a surface are faded.
            let spacing = spec.particle_size * 0.5;
            assert!(COVERT_SMOKE_SOFT_FADE_DISTANCE < spacing * 0.5);

            // An enemy standing in the plume core still sits behind full-opacity layers beyond
            // the short contact band (radius - fade_distance), preserving sightline occlusion.
            let unattenuated_depth = COVERT_SMOKE_DEFAULT_RADIUS - COVERT_SMOKE_SOFT_FADE_DISTANCE;
            let full_layers = ((unattenuated_depth / (spacing * 0.85)).floor() as i32).max(1);
            let soft_t = (1.0 - spec.core_opacity).powi(full_layers);
            assert!(
                soft_t < 0.05,
                "{quality:?}: enemy {soft_t} visible through soft smoke ({full_layers} full layers)"
            );
        }
    }
}
