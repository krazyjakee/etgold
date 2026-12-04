//! Budgeted dynamic combat [`PointLight`] pool with distance/intensity priority eviction
//! and smooth exponential decay.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::render::SkyPortalCamera;
use crate::vfx::particles::VfxQuality;

/// Smooth exponential decay constant (`exp(-4.60517) ≈ 0.01` at `elapsed == duration`).
const EXP_DECAY_LAMBDA: f32 = 4.605_170_2;

/// Default muzzle flash dynamic light lifetime in seconds (`MUZZLE_FLASH_TIME` 30 ms hold +
/// crisp 30 ms tail so 60 Hz frames always catch the full flash).
pub const MUZZLE_FLASH_DECAY_SEC: f32 = 0.06;

/// Peak-brightness plateau duration (seconds) matching ET:Legacy's `MUZZLE_FLASH_TIME = 30` ms.
pub const MUZZLE_FLASH_HOLD_SEC: f32 = 0.03;

/// ET:Legacy muzzle flash dynamic light radius (`trap_R_AddLightToScene(..., 320, ...)`,
/// `cg_weapons.c:2639`).
pub const MUZZLE_FLASH_DLIGHT_RANGE: f32 = 320.0;

/// Default explosion dynamic light lifetime in seconds.
pub const EXPLOSION_DECAY_SEC: f32 = 0.45;

/// Default flying panzerfaust/rocket dynamic light refresh lifetime in seconds.
pub const ROCKET_DECAY_SEC: f32 = 0.12;

/// Default flamethrower plume dynamic light lifetime in seconds.
pub const FLAMETHROWER_DECAY_SEC: f32 = 0.18;

/// Default burning tank firelight refresh lifetime in seconds.
pub const BURNING_TANK_DECAY_SEC: f32 = 0.75;

/// Combat light intensities are authored like metre-scale Bevy lumens, but the world is in
/// Quake units (~36 per metre, so `distance^2` is ~1300x larger, as for the map's static
/// lights in `render::lighting`): without this scale an 85 000 lm flamethrower light gives a
/// wall 50u away ~3 lux, invisible next to the exposure-cancelled lightmaps, so explosions,
/// flamethrowers and muzzle flashes lit nothing (and Visual Lab `#191` dynamic shadows of
/// those lights had nothing to darken).
pub const COMBAT_LIGHT_QUAKE_UNIT_SCALE: f32 = 36.0 * 36.0;

/// [`PointLight::intensity`] (lumens in Quake-unit space) of a combat light of `intensity`.
#[must_use]
pub fn combat_point_light_lumens(intensity: f32) -> f32 {
    intensity * COMBAT_LIGHT_QUAKE_UNIT_SCALE
}

/// Combat light categories with distinct default durations and eviction priority weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CombatLightKind {
    MuzzleFlash,
    Explosion,
    Rocket,
    Flamethrower,
    BurningTank,
}

impl CombatLightKind {
    /// Default smooth-decay duration in seconds for this light category.
    #[must_use]
    pub const fn default_duration_sec(self) -> f32 {
        match self {
            Self::MuzzleFlash => MUZZLE_FLASH_DECAY_SEC,
            Self::Explosion => EXPLOSION_DECAY_SEC,
            Self::Rocket => ROCKET_DECAY_SEC,
            Self::Flamethrower => FLAMETHROWER_DECAY_SEC,
            Self::BurningTank => BURNING_TANK_DECAY_SEC,
        }
    }

    /// Relative gameplay/visual importance weight during pool contention.
    #[must_use]
    pub const fn priority_weight(self) -> f32 {
        match self {
            Self::Explosion => 2.5,
            Self::Rocket => 1.6,
            Self::Flamethrower => 1.35,
            Self::BurningTank => 1.15,
            Self::MuzzleFlash => 1.0,
        }
    }
}

/// Buffered Bevy message requesting a pooled dynamic combat [`PointLight`].
#[derive(Message, Debug, Clone)]
pub struct SpawnCombatLightEvent {
    pub pos: Vec3,
    pub color: Color,
    pub intensity: f32,
    pub range: f32,
    pub duration_sec: f32,
    pub kind: CombatLightKind,
}

/// Pure request descriptor for [`CombatLightPool::try_allocate`].
#[derive(Debug, Clone, Copy)]
pub struct CombatLightRequest {
    pub pos: Vec3,
    pub color: Color,
    pub intensity: f32,
    pub range: f32,
    pub duration_sec: f32,
    pub kind: CombatLightKind,
}

impl From<&SpawnCombatLightEvent> for CombatLightRequest {
    fn from(ev: &SpawnCombatLightEvent) -> Self {
        Self {
            pos: ev.pos,
            color: ev.color,
            intensity: ev.intensity,
            range: ev.range,
            duration_sec: if !ev.duration_sec.is_finite() || ev.duration_sec > 0.0 {
                ev.duration_sec
            } else {
                ev.kind.default_duration_sec()
            },
            kind: ev.kind,
        }
    }
}

/// Active pooled dynamic combat light entry tracked by [`CombatLightPool`].
#[derive(Debug, Clone)]
pub struct ActiveCombatLight {
    pub id: u64,
    pub entity: Option<Entity>,
    pub pos: Vec3,
    pub color: Color,
    pub initial_intensity: f32,
    pub current_intensity: f32,
    pub range: f32,
    pub elapsed_sec: f32,
    pub duration_sec: f32,
    pub kind: CombatLightKind,
}

impl ActiveCombatLight {
    /// Computes the smooth exponentially decayed intensity at `elapsed_sec`.
    #[must_use]
    pub fn evaluate_intensity(initial_intensity: f32, elapsed_sec: f32, duration_sec: f32) -> f32 {
        if duration_sec <= 0.0 || elapsed_sec >= duration_sec {
            return 0.0;
        }
        let t = (elapsed_sec / duration_sec).clamp(0.0, 1.0);
        initial_intensity * (-EXP_DECAY_LAMBDA * t).exp()
    }

    /// Computes the decayed intensity for `kind` at `elapsed_sec`.
    ///
    /// Muzzle flashes hold full peak brightness across ET:Legacy's `MUZZLE_FLASH_TIME`
    /// ([`MUZZLE_FLASH_HOLD_SEC`] = 30 ms) and then snap off exponentially over the remaining tail,
    /// matching `trap_R_AddLightToScene` while remaining visible at 60 Hz.
    #[must_use]
    pub fn evaluate_intensity_for_kind(
        kind: CombatLightKind,
        initial_intensity: f32,
        elapsed_sec: f32,
        duration_sec: f32,
    ) -> f32 {
        if duration_sec <= 0.0 || elapsed_sec >= duration_sec {
            return 0.0;
        }
        if kind == CombatLightKind::MuzzleFlash && duration_sec > MUZZLE_FLASH_HOLD_SEC {
            if elapsed_sec <= MUZZLE_FLASH_HOLD_SEC {
                return initial_intensity;
            }
            let tail = duration_sec - MUZZLE_FLASH_HOLD_SEC;
            let t = ((elapsed_sec - MUZZLE_FLASH_HOLD_SEC) / tail).clamp(0.0, 1.0);
            return initial_intensity * (-EXP_DECAY_LAMBDA * t).exp();
        }
        Self::evaluate_intensity(initial_intensity, elapsed_sec, duration_sec)
    }

    /// Computes distance- and intensity-weighted eviction priority relative to `viewer_pos`.
    #[must_use]
    pub fn priority_score(&self, viewer_pos: Vec3) -> f32 {
        compute_priority(
            self.pos,
            self.current_intensity,
            self.range,
            self.kind,
            viewer_pos,
        )
    }
}

/// Computes priority score for a candidate or active combat light relative to `viewer_pos`.
#[inline]
#[must_use]
fn compute_priority(
    pos: Vec3,
    intensity: f32,
    range: f32,
    kind: CombatLightKind,
    viewer_pos: Vec3,
) -> f32 {
    let dist_sq = pos.distance_squared(viewer_pos);
    let range_sq = (range * range).max(1.0);
    let attenuation = 1.0 / (1.0 + dist_sq / range_sq);
    intensity.max(0.0) * attenuation * kind.priority_weight()
}

/// Result of attempting to allocate a light in [`CombatLightPool`].
#[derive(Debug, Clone)]
pub enum AllocationOutcome {
    /// Light accepted into the pool, optionally evicting a lower-priority active light.
    Allocated {
        id: u64,
        evicted: Option<ActiveCombatLight>,
    },
    /// Pool is at capacity and every active light has higher priority than the request.
    Rejected,
}

/// Budgeted pool managing dynamic combat [`PointLight`]s with priority eviction and
/// smooth exponential decay.
#[derive(Resource, Debug, Clone)]
pub struct CombatLightPool {
    max_lights: usize,
    active: Vec<ActiveCombatLight>,
    free_entities: Vec<Entity>,
    next_id: u64,
}

impl Default for CombatLightPool {
    fn default() -> Self {
        Self::new(VfxQuality::default().max_combat_lights())
    }
}

impl CombatLightPool {
    /// Creates a new pool capped at `max_lights` concurrent dynamic lights.
    #[must_use]
    pub fn new(max_lights: usize) -> Self {
        Self {
            max_lights,
            active: Vec::with_capacity(max_lights),
            free_entities: Vec::with_capacity(max_lights),
            next_id: 1,
        }
    }

    /// Pops an idle hidden pooled [`PointLight`] entity for reuse, if one is available.
    pub fn pop_free_entity(&mut self) -> Option<Entity> {
        self.free_entities.pop()
    }

    /// Returns an expired [`PointLight`] entity to the idle pool if total pooled entities stay
    /// within [`Self::max_lights`]; returns `false` if the caller should despawn it.
    pub fn recycle_entity(&mut self, entity: Entity) -> bool {
        if self.active.len() + self.free_entities.len() < self.max_lights {
            self.free_entities.push(entity);
            true
        } else {
            false
        }
    }

    /// Drains any idle pooled entities that exceed the current [`Self::max_lights`] cap.
    pub fn drain_excess_free_entities(&mut self) -> Vec<Entity> {
        let allowed_free = self.max_lights.saturating_sub(self.active.len());
        if self.free_entities.len() <= allowed_free {
            return Vec::new();
        }
        self.free_entities.split_off(allowed_free)
    }

    /// Configured maximum number of active dynamic combat lights.
    #[must_use]
    pub const fn max_lights(&self) -> usize {
        self.max_lights
    }

    /// Number of currently active dynamic combat lights.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Read-only view of active lights.
    #[must_use]
    pub fn active_lights(&self) -> &[ActiveCombatLight] {
        &self.active
    }

    /// Updates the maximum light budget, evicting lowest-priority lights if the cap shrunk.
    pub fn set_budget(&mut self, max_lights: usize, viewer_pos: Vec3) -> Vec<ActiveCombatLight> {
        self.max_lights = max_lights;
        let mut evicted = Vec::new();
        while self.active.len() > self.max_lights {
            if let Some(idx) = self.lowest_priority_index(viewer_pos) {
                evicted.push(self.active.swap_remove(idx));
            } else {
                break;
            }
        }
        evicted
    }

    /// Attempts to insert a new combat light, evicting the lowest-priority active light
    /// if the pool is full and the incoming light outranks it.
    pub fn try_allocate(&mut self, req: CombatLightRequest, viewer_pos: Vec3) -> AllocationOutcome {
        let linear = req.color.to_linear();
        let color_finite = linear.red.is_finite()
            && linear.green.is_finite()
            && linear.blue.is_finite()
            && linear.alpha.is_finite();
        if self.max_lights == 0
            || !req.pos.is_finite()
            || !req.intensity.is_finite()
            || req.intensity <= 0.0
            || !req.range.is_finite()
            || !req.duration_sec.is_finite()
            || req.duration_sec <= 0.0
            || !color_finite
        {
            return AllocationOutcome::Rejected;
        }
        let viewer_pos = if viewer_pos.is_finite() {
            viewer_pos
        } else {
            Vec3::ZERO
        };

        let incoming_priority =
            compute_priority(req.pos, req.intensity, req.range, req.kind, viewer_pos);

        let evicted = if self.active.len() >= self.max_lights {
            let Some(victim_idx) = self.lowest_priority_index(viewer_pos) else {
                return AllocationOutcome::Rejected;
            };
            let victim_priority = self.active[victim_idx].priority_score(viewer_pos);
            if incoming_priority <= victim_priority {
                return AllocationOutcome::Rejected;
            }
            Some(self.active.swap_remove(victim_idx))
        } else {
            None
        };

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);

        self.active.push(ActiveCombatLight {
            id,
            entity: None,
            pos: req.pos,
            color: req.color,
            initial_intensity: req.intensity,
            current_intensity: req.intensity,
            range: req.range.max(1.0),
            elapsed_sec: 0.0,
            duration_sec: req.duration_sec,
            kind: req.kind,
        });

        AllocationOutcome::Allocated { id, evicted }
    }

    /// Binds a spawned Bevy [`Entity`] to an active light slot by `id`.
    pub fn attach_entity(&mut self, id: u64, entity: Entity) {
        if let Some(slot) = self.active.iter_mut().find(|l| l.id == id) {
            slot.entity = Some(entity);
        }
    }

    /// Advances all active lights by `dt_sec`, applying smooth exponential intensity decay
    /// and returning any expired lights so their ECS entities can be despawned.
    pub fn tick(&mut self, dt_sec: f32) -> Vec<ActiveCombatLight> {
        let mut expired = Vec::new();
        let dt = crate::vfx::sanitize_nonneg_dt(dt_sec);

        let mut i = 0;
        while i < self.active.len() {
            let light = &mut self.active[i];
            light.elapsed_sec += dt;
            light.current_intensity = ActiveCombatLight::evaluate_intensity_for_kind(
                light.kind,
                light.initial_intensity,
                light.elapsed_sec,
                light.duration_sec,
            );
            if light.elapsed_sec >= light.duration_sec || light.current_intensity <= 1e-2 {
                expired.push(self.active.swap_remove(i));
            } else {
                i += 1;
            }
        }

        expired
    }

    fn lowest_priority_index(&self, viewer_pos: Vec3) -> Option<usize> {
        self.active
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                a.priority_score(viewer_pos)
                    .total_cmp(&b.priority_score(viewer_pos))
            })
            .map(|(idx, _)| idx)
    }
}

/// Main 3D world cameras (no sky portal / multiview preview cameras).
type ViewerCameras<'w, 's> = Query<
    'w,
    's,
    (&'static Camera, &'static GlobalTransform),
    (
        With<Camera3d>,
        Without<SkyPortalCamera>,
        Without<crate::render::multiview::MultiviewCamera>,
    ),
>;

/// Synchronizes [`CombatLightPool`] cap whenever [`VfxQuality`] changes.
pub fn sync_light_budget_from_quality(
    mut commands: Commands,
    quality: Res<VfxQuality>,
    mut pool: ResMut<CombatLightPool>,
    cameras: ViewerCameras,
) {
    if !quality.is_changed() {
        return;
    }
    let viewer_pos = active_viewer_pos(&cameras);
    for evicted in pool.set_budget(quality.max_combat_lights(), viewer_pos) {
        if let Some(entity) = evicted.entity {
            commands.entity(entity).try_despawn();
        }
    }
    for extra in pool.drain_excess_free_entities() {
        commands.entity(extra).try_despawn();
    }
}

/// World position of the first *active* main 3D camera (inactive cameras such as a parked
/// menu/demo camera must not drive light priority), or the origin when none is active.
fn active_viewer_pos(cameras: &ViewerCameras) -> Vec3 {
    cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map_or(Vec3::ZERO, |(_, tf)| tf.translation())
}

fn combat_light_bundle(req: CombatLightRequest) -> (PointLight, Transform, Visibility) {
    (
        PointLight {
            color: req.color,
            intensity: combat_point_light_lumens(req.intensity),
            range: req.range.max(1.0),
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_translation(req.pos),
        Visibility::Inherited,
    )
}

fn spawn_combat_light_entity(commands: &mut Commands, req: CombatLightRequest) -> Entity {
    commands.spawn(combat_light_bundle(req)).id()
}

/// Allocates pooled dynamic [`PointLight`]s in response to [`SpawnCombatLightEvent`]s, reusing
/// evicted or hidden pooled entities in place to avoid per-shot entity spawn/despawn churn.
#[allow(clippy::type_complexity)]
pub fn handle_combat_light_events(
    mut commands: Commands,
    mut events: MessageReader<SpawnCombatLightEvent>,
    mut pool: ResMut<CombatLightPool>,
    cameras: ViewerCameras,
    mut light_entities: Query<
        (&mut PointLight, &mut Transform, &mut Visibility),
        Without<Camera3d>,
    >,
    render_cvars: Option<Res<crate::render::image_quality::RenderCvarState>>,
) {
    // `r_dynamiclight 0`: no combat dlights at all (`R_AddLightToScene` early-out).
    if render_cvars.as_deref().is_some_and(|c| !c.dynamic_lights) {
        events.clear();
        return;
    }
    let viewer_pos = active_viewer_pos(&cameras);

    // Lights spawned during this run are not query-visible until commands apply; a same-frame
    // eviction overwrites their components in place instead of despawning/respawning (#215).
    let mut spawned_this_run: Vec<Entity> = Vec::new();
    for event in events.read() {
        let req = CombatLightRequest::from(event);
        match pool.try_allocate(req, viewer_pos) {
            AllocationOutcome::Allocated { id, evicted } => {
                let candidate = evicted
                    .and_then(|evicted_light| evicted_light.entity)
                    .or_else(|| pool.pop_free_entity());

                let entity = if let Some(reused) = candidate
                    && let Ok((mut point_light, mut tf, mut vis)) = light_entities.get_mut(reused)
                {
                    point_light.color = req.color;
                    point_light.intensity = combat_point_light_lumens(req.intensity);
                    point_light.range = req.range.max(1.0);
                    point_light.shadow_maps_enabled = false;
                    tf.translation = req.pos;
                    vis.set_if_neq(Visibility::Inherited);
                    reused
                } else if let Some(pending) = candidate
                    && spawned_this_run.contains(&pending)
                {
                    commands.entity(pending).insert(combat_light_bundle(req));
                    pending
                } else {
                    if let Some(stale) = candidate {
                        commands.entity(stale).try_despawn();
                    }
                    let fresh = spawn_combat_light_entity(&mut commands, req);
                    spawned_this_run.push(fresh);
                    fresh
                };
                pool.attach_entity(id, entity);
            }
            AllocationOutcome::Rejected => {}
        }
    }
}

/// Updates active [`PointLight`] intensities with smooth exponential decay and hides/recycles
/// expired lights back into [`CombatLightPool`].
pub fn tick_combat_light_pool(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut pool: ResMut<CombatLightPool>,
    mut lights: Query<(&mut PointLight, &mut Visibility)>,
) {
    let dt = crate::render::PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
    let expired = pool.tick(crate::vfx::clamp_visual_dt(dt));
    for light in expired {
        if let Some(entity) = light.entity {
            if pool.recycle_entity(entity) {
                if let Ok((mut point_light, mut vis)) = lights.get_mut(entity) {
                    point_light.intensity = 0.0;
                    vis.set_if_neq(Visibility::Hidden);
                } else {
                    commands.entity(entity).try_despawn();
                }
            } else {
                commands.entity(entity).try_despawn();
            }
        }
    }

    for slot in pool.active_lights() {
        if let Some(entity) = slot.entity
            && let Ok((mut point_light, _)) = lights.get_mut(entity)
        {
            point_light.intensity = combat_point_light_lumens(slot.current_intensity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(
        pos: Vec3,
        intensity: f32,
        duration_sec: f32,
        kind: CombatLightKind,
    ) -> CombatLightRequest {
        CombatLightRequest {
            pos,
            color: Color::WHITE,
            intensity,
            range: 200.0,
            duration_sec,
            kind,
        }
    }

    /// Combat lights must visibly light Quake-unit walls next to the exposure-cancelled
    /// lightmaps (default camera `EV100` 9.7): a flamethrower light reaches a wall 50u away
    /// with a contribution of the same order as baked light, a muzzle flash a wall 40u away.
    #[test]
    fn combat_lights_are_calibrated_for_quake_unit_distances() {
        let exposure = 2f32.powf(-9.7) / 1.2;
        let lit = |lumens: f32, dist: f32| {
            lumens / (4.0 * std::f32::consts::PI * dist * dist)
                * std::f32::consts::FRAC_1_PI
                * exposure
        };
        let flame = lit(combat_point_light_lumens(85_000.0), 50.0);
        let muzzle = lit(combat_point_light_lumens(45_000.0), 40.0);
        assert!(
            flame > 0.2 && flame < 2.0,
            "flamethrower wall light {flame}"
        );
        assert!(
            muzzle > 0.1 && muzzle < 2.0,
            "muzzle flash wall light {muzzle}"
        );
        // Unscaled (the old calibration) both were far below one 8-bit step.
        assert!(lit(85_000.0, 50.0) < 1.0 / 255.0);
    }

    #[test]
    fn combat_light_pool_enforces_budget_and_evicts_lowest_priority() {
        let mut pool = CombatLightPool::new(2);
        let viewer = Vec3::ZERO;

        // Fill pool with a distant weak muzzle flash and a close medium rocket light.
        let r1 = pool.try_allocate(
            req(
                Vec3::new(1000.0, 0.0, 0.0),
                20_000.0,
                MUZZLE_FLASH_DECAY_SEC,
                CombatLightKind::MuzzleFlash,
            ),
            viewer,
        );
        let id1 = match r1 {
            AllocationOutcome::Allocated { id, evicted } => {
                assert!(evicted.is_none());
                id
            }
            AllocationOutcome::Rejected => panic!("expected first allocation to succeed"),
        };

        let r2 = pool.try_allocate(
            req(
                Vec3::new(50.0, 0.0, 0.0),
                80_000.0,
                ROCKET_DECAY_SEC,
                CombatLightKind::Rocket,
            ),
            viewer,
        );
        assert!(matches!(
            r2,
            AllocationOutcome::Allocated { evicted: None, .. }
        ));
        assert_eq!(pool.active_count(), 2);

        // Even weaker distant flash should be rejected when pool is full.
        let r_reject = pool.try_allocate(
            req(
                Vec3::new(2000.0, 0.0, 0.0),
                10_000.0,
                MUZZLE_FLASH_DECAY_SEC,
                CombatLightKind::MuzzleFlash,
            ),
            viewer,
        );
        assert!(matches!(r_reject, AllocationOutcome::Rejected));
        assert_eq!(pool.active_count(), 2);

        // Close high-intensity explosion must evict the distant weak flash (id1).
        let r3 = pool.try_allocate(
            req(
                Vec3::new(40.0, 0.0, 0.0),
                300_000.0,
                EXPLOSION_DECAY_SEC,
                CombatLightKind::Explosion,
            ),
            viewer,
        );
        match r3 {
            AllocationOutcome::Allocated { evicted, .. } => {
                let evicted = evicted.expect("must evict lowest-priority light");
                assert_eq!(evicted.id, id1);
            }
            AllocationOutcome::Rejected => {
                panic!("close explosion must outrank distant muzzle flash")
            }
        }
        assert_eq!(pool.active_count(), 2);
    }

    #[test]
    fn combat_light_pool_decays_exponentially_and_expires() {
        let mut pool = CombatLightPool::new(4);
        let _ = pool.try_allocate(
            req(
                Vec3::ZERO,
                100_000.0,
                MUZZLE_FLASH_DECAY_SEC,
                CombatLightKind::MuzzleFlash,
            ),
            Vec3::ZERO,
        );
        let _ = pool.try_allocate(
            req(
                Vec3::ZERO,
                200_000.0,
                EXPLOSION_DECAY_SEC,
                CombatLightKind::Explosion,
            ),
            Vec3::ZERO,
        );

        // Step through muzzle flash hold window (0.03s = MUZZLE_FLASH_TIME): holds peak intensity.
        let expired_hold = pool.tick(0.03);
        assert!(expired_hold.is_empty());
        let muzzle = pool
            .active_lights()
            .iter()
            .find(|l| l.kind == CombatLightKind::MuzzleFlash)
            .expect("muzzle flash still active at 0.03s");
        assert!((muzzle.current_intensity - 100_000.0).abs() < 1e-2);

        // Step into tail decay (total 0.045s): intensity decays monotonically.
        let expired_tail = pool.tick(0.015);
        assert!(expired_tail.is_empty());
        let muzzle = pool
            .active_lights()
            .iter()
            .find(|l| l.kind == CombatLightKind::MuzzleFlash)
            .expect("muzzle flash still active at 0.045s");
        assert!(muzzle.current_intensity > 0.0 && muzzle.current_intensity < 50_000.0);

        // Step past muzzle flash (total 0.07s): muzzle flash expires while explosion remains.
        let expired_mid = pool.tick(0.025);
        assert_eq!(expired_mid.len(), 1);
        assert_eq!(expired_mid[0].kind, CombatLightKind::MuzzleFlash);
        assert_eq!(pool.active_count(), 1);

        // Step past explosion (total > 0.45s): explosion expires too.
        let expired_end = pool.tick(0.42);
        assert_eq!(expired_end.len(), 1);
        assert_eq!(expired_end[0].kind, CombatLightKind::Explosion);
        assert_eq!(pool.active_count(), 0);
    }

    #[test]
    fn same_frame_light_eviction_reuses_pending_entity_and_ignores_inactive_cameras() {
        let mut app = App::new();
        app.insert_resource(CombatLightPool::new(1))
            .add_message::<SpawnCombatLightEvent>()
            .add_systems(Update, handle_combat_light_events);
        // An inactive camera far away must not drive priority; the active one sits at origin.
        app.world_mut().spawn((
            Camera3d::default(),
            Camera {
                is_active: false,
                ..default()
            },
            GlobalTransform::from(Transform::from_xyz(90_000.0, 0.0, 0.0)),
        ));
        app.world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY));
        {
            let mut msgs = app
                .world_mut()
                .resource_mut::<Messages<SpawnCombatLightEvent>>();
            for intensity in [10_000.0, 90_000.0] {
                msgs.write(SpawnCombatLightEvent {
                    pos: Vec3::new(10.0, 0.0, 0.0),
                    color: Color::WHITE,
                    intensity,
                    range: 200.0,
                    duration_sec: EXPLOSION_DECAY_SEC,
                    kind: CombatLightKind::Explosion,
                });
            }
        }
        app.update();

        let mut lights = app.world_mut().query::<&PointLight>();
        let intensities: Vec<f32> = lights.iter(app.world()).map(|l| l.intensity).collect();
        assert_eq!(
            intensities,
            vec![combat_point_light_lumens(90_000.0)],
            "evicted pending light is reused in place"
        );
        let pool = app.world().resource::<CombatLightPool>();
        assert_eq!(pool.active_count(), 1);
        assert!(pool.active_lights()[0].entity.is_some());
    }

    #[test]
    fn r_dynamiclight_zero_spawns_no_combat_lights() {
        let mut app = App::new();
        let cvars = crate::render::image_quality::RenderCvarState {
            dynamic_lights: false,
            ..Default::default()
        };
        app.insert_resource(CombatLightPool::new(4))
            .insert_resource(cvars)
            .add_message::<SpawnCombatLightEvent>()
            .add_systems(Update, handle_combat_light_events);
        app.world_mut()
            .resource_mut::<Messages<SpawnCombatLightEvent>>()
            .write(SpawnCombatLightEvent {
                pos: Vec3::ZERO,
                color: Color::WHITE,
                intensity: 50_000.0,
                range: 200.0,
                duration_sec: ROCKET_DECAY_SEC,
                kind: CombatLightKind::Rocket,
            });
        app.update();
        assert_eq!(app.world().resource::<CombatLightPool>().active_count(), 0);
        let mut lights = app.world_mut().query::<&PointLight>();
        assert_eq!(lights.iter(app.world()).count(), 0);
    }

    #[test]
    fn combat_light_pool_rejects_non_finite_requests() {
        let mut pool = CombatLightPool::new(4);
        let base = req(Vec3::ZERO, 50_000.0, 0.2, CombatLightKind::Explosion);

        let bad_cases = [
            CombatLightRequest {
                pos: Vec3::new(f32::NAN, 0.0, 0.0),
                ..base
            },
            CombatLightRequest {
                intensity: f32::NAN,
                ..base
            },
            CombatLightRequest {
                intensity: f32::INFINITY,
                ..base
            },
            CombatLightRequest {
                range: f32::NAN,
                ..base
            },
            CombatLightRequest {
                duration_sec: f32::NAN,
                ..base
            },
            CombatLightRequest {
                color: Color::LinearRgba(LinearRgba::new(f32::NAN, 1.0, 1.0, 1.0)),
                ..base
            },
        ];
        for bad in bad_cases {
            assert!(matches!(
                pool.try_allocate(bad, Vec3::ZERO),
                AllocationOutcome::Rejected
            ));
        }
        assert_eq!(pool.active_count(), 0);
    }
}
