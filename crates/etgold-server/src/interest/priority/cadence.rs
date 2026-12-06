//! Per-entity sparse update cadence tracking mirroring client-side `RemoteMotionTracks`
//! extra interpolation delay on the ETGold Native path.

use etgold_net::EntityState;
use etgold_physics::EntityFlags;
use glam::Vec3;

/// Largest per-entity extra interpolation delay (ms) that an ETGold Native client applies to
/// sparsely updated distant players and vehicles (`etgold_cgame::interp::remote`).
pub(super) const MAX_SPARSE_INTERP_DELAY_MS: i32 = 150;

/// Native snapshot interval in milliseconds (`sv_fps = 20`, matching `DEFAULT_INTERVAL_MS` in
/// `etgold_cgame::interp::remote`).
pub(super) const NATIVE_SNAP_INTERVAL_MS: f32 = 50.0;

/// Time (ms) over which a remote entity's extra interpolation delay slews to a new target
/// (`DELAY_SLEW_MS` in `etgold_cgame::interp::remote`).
const SPARSE_DELAY_SLEW_MS: f64 = 750.0;

/// Moving-average weight for newly observed update gaps (`INTERVAL_EMA_WEIGHT` in
/// `etgold_cgame::interp::remote`).
const SPARSE_INTERVAL_EMA_WEIGHT: f32 = 0.25;

/// Update gaps longer than this (ms) are idle periods, not a send cadence (`MAX_CADENCE_GAP_MS`
/// in `etgold_cgame::interp::remote`).
const SPARSE_MAX_CADENCE_GAP_MS: u64 = 600;

/// Speed slack (u/s) in the client's warp detector (`WARP_SLACK_SPEED` in
/// `etgold_cgame::interp::remote`).
const SPARSE_WARP_SLACK_SPEED: f32 = 400.0;

/// Distance slack (units) in the client's warp detector (`WARP_SLACK_DIST` in
/// `etgold_cgame::interp::remote`).
const SPARSE_WARP_SLACK_DIST: f32 = 128.0;

/// `EF_TELEPORT_BIT`: flips on respawn / teleport so client tracks reset their delay.
pub(super) const EF_TELEPORT_BIT: i32 = EntityFlags::TELEPORT_BIT.bits() as i32;

/// Motion fields that distinguish fresh updates from carry-forward frames on the client's
/// `RemoteMotionTracks` (`etgold-cgame/src/interp/remote.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SparseSampleKey {
    pos_base: Vec3,
    pos_delta: Vec3,
    apos_base: Vec3,
    angles: Vec3,
    angles2: Vec3,
}

impl SparseSampleKey {
    #[inline]
    fn of(ent: &EntityState) -> Self {
        Self {
            pos_base: ent.pos.tr_base,
            pos_delta: ent.pos.tr_delta,
            apos_base: ent.apos.tr_base,
            angles: ent.angles,
            angles2: ent.angles2,
        }
    }
}

/// Mirror of client-side `RemoteMotionTracks` per-entity extra interpolation delay state for a
/// single `(viewer, entity)` pair on the ETGold Native path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct EntityCadenceTrack {
    e_type: i32,
    teleport_bit: i32,
    key: SparseSampleKey,
    has_sample: bool,
    last_sample_tick: u64,
    last_origin: Vec3,
    last_velocity: Vec3,
    interval_ms: f32,
    delay_from_ms: f64,
    delay_to_ms: f64,
    delay_change_ms: f64,
}

impl EntityCadenceTrack {
    pub(super) fn new(e_type: i32, teleport_bit: i32, now_ms: f64) -> Self {
        Self {
            e_type,
            teleport_bit,
            key: SparseSampleKey::default(),
            has_sample: false,
            last_sample_tick: 0,
            last_origin: Vec3::ZERO,
            last_velocity: Vec3::ZERO,
            interval_ms: NATIVE_SNAP_INTERVAL_MS,
            delay_from_ms: 0.0,
            delay_to_ms: 0.0,
            delay_change_ms: now_ms,
        }
    }

    pub(super) fn delay_at(&self, now_ms: f64) -> f64 {
        let t = ((now_ms - self.delay_change_ms) / SPARSE_DELAY_SLEW_MS).clamp(0.0, 1.0);
        let delay = self.delay_from_ms + (self.delay_to_ms - self.delay_from_ms) * t;
        if delay.is_finite() {
            delay.clamp(0.0, f64::from(MAX_SPARSE_INTERP_DELAY_MS))
        } else {
            0.0
        }
    }

    fn retarget_delay(&mut self, now_ms: f64) {
        let target = f64::from(self.interval_ms - NATIVE_SNAP_INTERVAL_MS)
            .clamp(0.0, f64::from(MAX_SPARSE_INTERP_DELAY_MS));
        self.delay_from_ms = self.delay_at(now_ms);
        self.delay_to_ms = target;
        self.delay_change_ms = now_ms;
    }

    pub(super) fn record_fresh(&mut self, ent: &EntityState, current_tick: u64, now_ms: f64) {
        let teleport_bit = ent.e_flags & EF_TELEPORT_BIT;
        if !self.has_sample || self.e_type != ent.e_type || self.teleport_bit != teleport_bit {
            *self = Self::new(ent.e_type, teleport_bit, now_ms);
        }
        let key = SparseSampleKey::of(ent);
        if self.has_sample && self.key == key {
            return;
        }
        self.key = key;
        let origin = ent.pos.tr_base;
        let velocity = ent.pos.tr_delta;
        if self.has_sample {
            let tick_gap = current_tick.saturating_sub(self.last_sample_tick);
            if tick_gap == 0 {
                self.last_origin = origin;
                self.last_velocity = velocity;
                return;
            }
            let gap_ms = tick_gap.saturating_mul(NATIVE_SNAP_INTERVAL_MS as u64);
            let max_speed = self.last_velocity.length().max(velocity.length());
            let warp_limit = (max_speed * 2.0 + SPARSE_WARP_SLACK_SPEED) * gap_ms as f32 * 0.001
                + SPARSE_WARP_SLACK_DIST;
            let warped = origin.distance(self.last_origin) > warp_limit;
            if !warped && gap_ms <= SPARSE_MAX_CADENCE_GAP_MS {
                self.interval_ms += (gap_ms as f32 - self.interval_ms) * SPARSE_INTERVAL_EMA_WEIGHT;
            }
        }
        self.has_sample = true;
        self.last_sample_tick = current_tick;
        self.last_origin = origin;
        self.last_velocity = velocity;
        self.retarget_delay(now_ms);
    }
}
