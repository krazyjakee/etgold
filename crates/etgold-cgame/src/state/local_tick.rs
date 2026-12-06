//! Sub-tick interpolation of the locally predicted player between fixed physics steps.

use etgold_net::PlayerState;
use etgold_physics::EntityFlags;
use glam::Vec3;

use crate::bg_public::EF_TELEPORT_BIT;
use crate::interp::carry_point_with_mover;
use crate::predict::MoverPose;

/// Previous/current tick origins of the local predicted player for smooth sub-tick interpolation
/// between fixed `com_maxfps` physics steps (mouse look is applied instantaneously, never lerped).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct LocalTickInterp {
    prev_origin: Option<Vec3>,
    curr_origin: Option<Vec3>,
    prev_time_ms: i32,
    curr_time_ms: i32,
    /// Positive quantization lead (`curr_time_ms - render_time_ms`, clamped `>= 0`) recorded when
    /// `pmove_fixed 1` rounds `ps.command_time` ahead of `render_time_ms`. Adding it back keeps
    /// sub-tick `alpha` sweeping smoothly across `[0, 1]` instead of clamping to `0.0`.
    curr_lead_ms: i32,
    last_eflags: i32,
    last_client_num: i32,
    /// Last emitted `"You are near <objective>"` trigger `(objective_index, name_hash, time_ms)`
    /// so steady render frames inside a trigger skip redundant `format!` + alert churn.
    near_objective: Option<(u8, u64, i32)>,
}

impl LocalTickInterp {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns `true` when an objective proximity print should be emitted this frame: immediately
    /// on entering a trigger or switching to a different objective/name, or once every `refresh_ms`
    /// while remaining inside the same trigger so the 250 ms HUD fade timer stays alive.
    pub(super) fn should_emit_near_objective(
        &mut self,
        index: u8,
        name_hash: u64,
        time_ms: i32,
        refresh_ms: i32,
    ) -> bool {
        let should_emit = match self.near_objective {
            Some((prev_idx, prev_hash, prev_time))
                if prev_idx == index && prev_hash == name_hash =>
            {
                time_ms < prev_time || time_ms - prev_time >= refresh_ms
            }
            _ => true,
        };
        if should_emit {
            self.near_objective = Some((index, name_hash, time_ms));
        }
        should_emit
    }

    /// Forgets the last emitted proximity objective when the player leaves all triggers.
    pub(super) fn clear_near_objective(&mut self) {
        self.near_objective = None;
    }

    /// Cached latest-tick origin shifted into the current prediction chain and mover pose, paired
    /// with its `command_time`, for computing the exact vertical step delta before [`Self::sample`].
    pub(super) fn pre_step_origin(
        &self,
        ps: &PlayerState,
        correction: Vec3,
        mover_step: Option<(MoverPose, MoverPose)>,
    ) -> Option<(Vec3, i32)> {
        let mut origin = self.curr_origin?;
        if correction != Vec3::ZERO && correction.is_finite() {
            origin -= correction;
        }
        if let Some((old_pose, new_pose)) = mover_step {
            origin = carry_point_with_mover(origin, old_pose, new_pose).0;
        }
        let mounted_tank =
            EntityFlags::from_bits_truncate(ps.e_flags as u32).contains(EntityFlags::MOUNTEDTANK);
        let teleported = ((ps.e_flags ^ self.last_eflags) & EF_TELEPORT_BIT) != 0
            || ps.client_num != self.last_client_num
            || (ps.origin - origin).length_squared() > 128.0 * 128.0
            || ps.command_time < self.curr_time_ms;
        if teleported || mounted_tank {
            return None;
        }
        Some((origin, self.curr_time_ms))
    }

    /// Records the latest predicted state without interpolating (used when `tick_interval_ms <= 1`,
    /// e.g. `com_maxfps 0`, so [`Self::pre_step_origin`] still supplies exact stair step deltas).
    pub(super) fn record_unsampled(&mut self, ps: &PlayerState) {
        self.prev_origin = Some(ps.origin);
        self.curr_origin = Some(ps.origin);
        self.prev_time_ms = ps.command_time;
        self.curr_time_ms = ps.command_time;
        self.curr_lead_ms = 0;
        self.last_eflags = ps.e_flags;
        self.last_client_num = ps.client_num;
    }

    /// `correction` is [`PredictionState::take_frame_correction`]: when this frame's replay moved the
    /// prediction chain (snapshot reconciliation), the cached tick origins came from the old chain
    /// and are shifted onto the new one. Without that, `prev` stays on the old chain while `curr`
    /// and the `cg_errordecay` offset both account for the correction, popping the view by up to
    /// the full error every corrected snapshot while moving.
    ///
    /// `mover_step` is [`PredictionState::take_frame_mover_step`]: applied *after* `correction`
    /// (which is measured in the previous frame's mover pose) so cached tick origins ride along
    /// with the vehicle's continuous rendered motion instead of lagging or beat-aliasing by one
    /// `com_maxfps` tick against the vehicle underneath.
    ///
    /// `step_absorbed` is the vertical stair/slope delta absorbed into [`ViewState::on_step`] this
    /// frame: lifting the cached origins' Z by `step_absorbed` before sub-tick blending prevents
    /// `prev.lerp(curr, alpha)` from holding Z back while `CG_StepOffset` simultaneously subtracts
    /// `step_change` (which otherwise plunges the camera downward on every step).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample(
        &mut self,
        ps: &PlayerState,
        render_time_ms: i32,
        sub_ms: f32,
        tick_interval_ms: i32,
        correction: Vec3,
        mover_step: Option<(MoverPose, MoverPose)>,
        step_absorbed: f32,
    ) -> Vec3 {
        if correction != Vec3::ZERO && correction.is_finite() {
            self.prev_origin = self.prev_origin.map(|o| o - correction);
            self.curr_origin = self.curr_origin.map(|o| o - correction);
        }
        if let Some((old_pose, new_pose)) = mover_step {
            self.prev_origin = self
                .prev_origin
                .map(|o| carry_point_with_mover(o, old_pose, new_pose).0);
            self.curr_origin = self
                .curr_origin
                .map(|o| carry_point_with_mover(o, old_pose, new_pose).0);
        }
        if step_absorbed > 0.0 && step_absorbed.is_finite() {
            self.prev_origin = self
                .prev_origin
                .map(|o| Vec3::new(o.x, o.y, o.z + step_absorbed));
            self.curr_origin = self
                .curr_origin
                .map(|o| Vec3::new(o.x, o.y, o.z + step_absorbed));
        }
        let raw_origin = ps.origin;
        let cmd_time = ps.command_time;
        let mounted_tank =
            EntityFlags::from_bits_truncate(ps.e_flags as u32).contains(EntityFlags::MOUNTEDTANK);
        let teleported = self.curr_origin.is_some()
            && (((ps.e_flags ^ self.last_eflags) & EF_TELEPORT_BIT) != 0
                || ps.client_num != self.last_client_num
                || self
                    .curr_origin
                    .is_some_and(|prev| (raw_origin - prev).length_squared() > 128.0 * 128.0)
                || cmd_time < self.curr_time_ms);
        self.last_eflags = ps.e_flags;
        self.last_client_num = ps.client_num;

        // Mounted tank gunners have zero local pmove translation; their origin is already driven
        // continuously by the tank's rendered pose at `(render_time_ms, sub_ms)`, so bypass the
        // 1-tick (`tick_interval_ms`) pmove blend to keep zero lag against the tank underneath.
        if self.curr_origin.is_none() || teleported || mounted_tank {
            self.prev_origin = Some(raw_origin);
            self.curr_origin = Some(raw_origin);
            self.prev_time_ms = cmd_time;
            self.curr_time_ms = cmd_time;
            self.curr_lead_ms = cmd_time.saturating_sub(render_time_ms).clamp(0, 64);
            return raw_origin;
        }

        if cmd_time > self.curr_time_ms {
            // Always blend across exactly one tick (view = position at `render_time - tick`).
            // A render frame longer than a tick (hitch, 60 Hz VSync) emits several usercmds at
            // once; blending from the stale origin several ticks back made the view lag jump
            // from one tick to 2-3 ticks and back (speed spikes while running). Reconstruct
            // the origin one tick before `cmd_time` on the old->new segment instead.
            let tick = tick_interval_ms.max(1);
            let prev_time = cmd_time - tick;
            let old_time = self.curr_time_ms;
            let old_origin = self.curr_origin.unwrap_or(raw_origin);
            if prev_time > old_time {
                let f = (prev_time - old_time) as f32 / (cmd_time - old_time) as f32;
                self.prev_origin = Some(old_origin.lerp(raw_origin, f));
                self.prev_time_ms = prev_time;
            } else {
                self.prev_origin = Some(old_origin);
                self.prev_time_ms = old_time;
            }
            self.curr_origin = Some(raw_origin);
            self.curr_time_ms = cmd_time;
            // Under `pmove_fixed 1`, `ps.command_time` rounds up by `0..pmove_msec` ahead of
            // `render_time_ms`; record that positive lead so `alpha` still sweeps `[0, 1]`
            // continuously instead of pinning at `0.0` until `render_time_ms` catches up.
            self.curr_lead_ms = cmd_time.saturating_sub(render_time_ms).clamp(0, 64);
        } else {
            // Same tick (intermediate render frame or server reconciliation): keep latest origin.
            self.curr_origin = Some(raw_origin);
        }

        let (Some(prev), Some(curr)) = (self.prev_origin, self.curr_origin) else {
            return raw_origin;
        };
        let span = (self.curr_time_ms - self.prev_time_ms).max(tick_interval_ms);
        if span <= 0 || span > 200 {
            return curr;
        }
        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // Subtract in integer milliseconds first: server times on a long-running server are
        // ~1e9 ms, where `f32` resolution is 64 ms, which collapsed `alpha` to 0 / 1 (the view
        // froze for a frame then jumped a whole tick while moving).
        let effective_render_ms = render_time_ms.saturating_add(self.curr_lead_ms);
        let since_tick = effective_render_ms.saturating_sub(self.curr_time_ms) as f32 + sub;
        let alpha = (since_tick / span as f32).clamp(0.0, 1.0);
        prev.lerp(curr, alpha)
    }
}
