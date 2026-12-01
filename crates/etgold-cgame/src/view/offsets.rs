//! Damage kick, stair step / landing, crouch / prone and camera shake eye offsets
//! (`CG_DamageFeedback`, `CG_StepOffset`, `CG_OffsetFirstPersonView`, `CG_Shake`).

use super::*;

impl ViewState {
    /// `CG_DamageFeedback`: start a view kick away from the damage direction.
    pub fn damage_feedback(
        &mut self,
        yaw_byte: i32,
        pitch_byte: i32,
        damage: i32,
        health: i32,
        view_angles: Vec3,
        time: i32,
    ) {
        let scale = if health < 40 {
            1.0
        } else {
            40.0 / health as f32
        };
        let kick = (damage as f32 * scale).clamp(5.0, 10.0);
        if yaw_byte == 255 && pitch_byte == 255 {
            self.v_dmg_roll = 0.0;
            self.v_dmg_pitch = -kick;
        } else {
            let angles = Vec3::new(
                pitch_byte as f32 / 255.0 * 360.0,
                yaw_byte as f32 / 255.0 * 360.0,
                0.0,
            );
            let dir = -angle_vectors(angles).0;
            let (forward, right, _) = angle_vectors(view_angles);
            let front = dir.dot(forward);
            let left = dir.dot(-right);
            self.v_dmg_roll = kick * left;
            self.v_dmg_pitch = -kick * front;
        }
        self.damage_time = time;
    }

    /// `CG_TransitionPlayerState` damage check: a new `damageEvent` with a non-zero count kicks.
    /// The first state seen (or a follow switch) only primes the tracker.
    pub fn check_damage(&mut self, ps: &PlayerState, view_angles: Vec3, time: i32) {
        let key = (ps.client_num, ps.damage_event);
        let prev = self.last_damage_event.replace(key);
        if let Some((client, event)) = prev
            && client == ps.client_num
            && event != ps.damage_event
            && ps.damage_count != 0
        {
            self.damage_feedback(
                ps.damage_yaw,
                ps.damage_pitch,
                ps.damage_count,
                i32::from(ps.stats[STAT_HEALTH]),
                view_angles,
                time,
            );
        }
    }

    /// Current damage kick `(pitch, roll)` offsets (`CG_OffsetFirstPersonView`).
    #[must_use]
    pub fn damage_kick(&self, time: i32) -> (f32, f32) {
        if self.damage_time == 0 {
            return (0.0, 0.0);
        }
        let elapsed = (time - self.damage_time) as f32;
        let ratio = if elapsed < DAMAGE_DEFLECT_TIME as f32 {
            elapsed.max(0.0) / DAMAGE_DEFLECT_TIME as f32
        } else {
            1.0 - (elapsed - DAMAGE_DEFLECT_TIME as f32) / DAMAGE_RETURN_TIME as f32
        };
        if ratio <= 0.0 {
            return (0.0, 0.0);
        }
        (ratio * self.v_dmg_pitch, ratio * self.v_dmg_roll)
    }

    /// Cancels any active stair-step smoothing (teleport, respawn, follow switch, restart).
    pub fn clear_step(&mut self) {
        self.step_change = 0.0;
        self.step_time_sub = 0.0;
    }

    /// Smooths an exact upward stair / slope step (`step` units) over [`STEP_TIME`] (`200 ms`),
    /// capped at [`MAX_STEP_CHANGE`] (`32` units), and returns the exact vertical delta absorbed
    /// into `cg.stepChange` (`new_step_change - remaining_old_step`).
    ///
    /// Callers using sub-tick position interpolation (`LocalTickInterp` online or
    /// `prev_origin.lerp(origin, alpha)` offline) must lift their cached previous-tick Z by the
    /// returned amount so the smoothed eye stays continuous at `alpha = 0` instead of plunging
    /// downward before the tick lerp catches up.
    pub fn on_step(&mut self, step: f32, time: i32, sub_ms: f32, interpolated: bool) -> f32 {
        if interpolated || !step.is_finite() || step <= 0.0 {
            return 0.0;
        }
        let sub = sanitize_sub_ms(sub_ms);
        // Stepping up before a previous step completed keeps the rest of it.
        let delta = (time - self.step_time) as f32 + (sub - self.step_time_sub);
        let old_step = if (0.0..STEP_TIME as f32).contains(&delta) {
            self.step_change * (STEP_TIME as f32 - delta) / STEP_TIME as f32
        } else {
            0.0
        };
        let next = (old_step + step).min(MAX_STEP_CHANGE);
        let absorbed = (next - old_step).max(0.0);
        self.step_change = next;
        self.step_time = time;
        self.step_time_sub = sub;
        absorbed
    }

    /// Starts a landing dip (`cg.landChange`, negative units) at `time + sub_ms`.
    pub fn on_land(&mut self, change: f32, time: i32, sub_ms: f32) {
        if !change.is_finite() {
            return;
        }
        self.land_change = change;
        self.land_time = time;
        self.land_time_sub = sanitize_sub_ms(sub_ms);
    }

    /// `CG_OffsetFirstPersonView` fall height and `CG_StepOffset` at `time + sub_ms`: the
    /// vertical eye offset of the landing dip and the remaining stair step so high-refresh
    /// renders glide continuously between physics ticks.
    pub fn step_and_land_offset_sub(&mut self, time: i32, sub_ms: f32) -> f32 {
        let sub = sanitize_sub_ms(sub_ms);
        let mut z = 0.0;

        let land_delta = (time - self.land_time) as f32 + (sub - self.land_time_sub);
        if land_delta < 0.0 {
            self.land_time = time - (LAND_DEFLECT_TIME + LAND_RETURN_TIME);
            self.land_time_sub = 0.0;
            self.land_change = 0.0;
        } else if land_delta < LAND_DEFLECT_TIME as f32 {
            z += self.land_change * (land_delta / LAND_DEFLECT_TIME as f32);
        } else if land_delta < (LAND_DEFLECT_TIME + LAND_RETURN_TIME) as f32 {
            let f = 1.0 - (land_delta - LAND_DEFLECT_TIME as f32) / LAND_RETURN_TIME as f32;
            z += self.land_change * f;
        }

        let step_delta = (time - self.step_time) as f32 + (sub - self.step_time_sub);
        if step_delta < 0.0 {
            self.step_time = time;
            self.step_time_sub = sub;
            self.step_change = 0.0;
        } else if step_delta < STEP_TIME as f32 && self.step_change != 0.0 {
            z -= self.step_change * (STEP_TIME as f32 - step_delta) / STEP_TIME as f32;
        }
        z
    }

    /// Cancels any active crouch / prone viewheight transition (teleport, respawn, follow switch).
    pub fn clear_duck(&mut self) {
        self.duck_change = 0.0;
        self.duck_duration = 0;
        self.duck_time_sub = 0.0;
    }

    /// Starts (or seamlessly retargets) a crouch / prone viewheight transition
    /// (`CG_TransitionPlayerState` `cg.duckChange` / `cg.duckTime`).
    ///
    /// Preserves the remaining offset if a previous transition is still in flight so rapid
    /// stance reversals (e.g. stand -> crouch -> stand or crouch -> prone) never pop.
    pub fn on_viewheight_change(
        &mut self,
        prev_viewheight: i32,
        new_viewheight: i32,
        prone: bool,
        time: i32,
    ) {
        self.on_viewheight_change_sub(prev_viewheight, new_viewheight, prone, time, 0.0);
    }

    /// Sub-millisecond variant of [`Self::on_viewheight_change`].
    pub fn on_viewheight_change_sub(
        &mut self,
        prev_viewheight: i32,
        new_viewheight: i32,
        prone: bool,
        time: i32,
        sub_ms: f32,
    ) {
        if prev_viewheight == new_viewheight {
            return;
        }
        let sub = sanitize_sub_ms(sub_ms);
        let prev_offset = if self.duck_duration > 0 && self.duck_change != 0.0 {
            let delta = (time - self.duck_time) as f32 + (sub - self.duck_time_sub);
            let dur = self.duck_duration as f32;
            if delta >= 0.0 && delta < dur {
                -self.duck_change * (dur - delta) / dur
            } else {
                0.0
            }
        } else {
            0.0
        };
        self.duck_change = (new_viewheight - prev_viewheight) as f32 - prev_offset;
        self.duck_time = time;
        self.duck_time_sub = sub;
        self.duck_duration = if prone { PRONE_TIME } else { DUCK_TIME };
    }

    /// `CG_TransitionPlayerState` viewheight check: detects changes in `ps.viewheight` and
    /// triggers `DUCK_TIME` / `PRONE_TIME` eye smoothing. First state, teleports, follow-target
    /// switches and respawns only prime the tracker without smoothing.
    pub fn check_viewheight_sub(
        &mut self,
        ps: &PlayerState,
        time: i32,
        sub_ms: f32,
        teleported: bool,
    ) {
        let spawn_count = i32::from(ps.persistant[PERS_SPAWN_COUNT]);
        let next = (ps.client_num, spawn_count, ps.viewheight);
        let prev = self.last_viewheight.replace(next);
        if teleported {
            self.clear_step();
            self.clear_duck();
            return;
        }
        let Some((prev_client, prev_spawn, prev_vh)) = prev else {
            return;
        };
        if prev_client != ps.client_num || prev_spawn != spawn_count {
            self.clear_step();
            self.clear_duck();
            return;
        }
        if prev_vh != ps.viewheight {
            let prone = eflags(ps).contains(EntityFlags::PRONE);
            self.on_viewheight_change_sub(prev_vh, ps.viewheight, prone, time, sub_ms);
        }
    }

    /// `CG_OffsetFirstPersonView` crouch / prone eye offset at `time + sub_ms` (used by
    /// decoupled fixed-tick offline physics and high-refresh online renders).
    pub fn duck_offset_sub(&mut self, prone: bool, time: i32, sub_ms: f32) -> f32 {
        let duration = if prone { PRONE_TIME } else { DUCK_TIME };
        let sub = sanitize_sub_ms(sub_ms);
        let delta = (time - self.duck_time) as f32 + (sub - self.duck_time_sub);
        if delta < 0.0 {
            self.duck_time = time - duration;
            self.clear_duck();
            return 0.0;
        }
        let dur = duration as f32;
        if delta < dur && self.duck_change != 0.0 {
            -self.duck_change * (dur - delta) / dur
        } else {
            0.0
        }
    }

    /// `CG_StartShakeCamera`.
    pub fn start_shake(&mut self, scale: f32, time: i32) {
        self.shake_scale = scale;
        self.shake_length = 1000.0 * scale * scale;
        self.shake_time = time + self.shake_length as i32;
        self.shake_phase = self.crandom() * PI;
    }

    /// `EV_SHAKE`: shake when within `radius` (`onFireStart`) of the explosion.
    pub fn on_shake_event(
        &mut self,
        view_origin: Vec3,
        event_origin: Vec3,
        radius: i32,
        time: i32,
    ) {
        if radius <= 0 {
            return;
        }
        let len = view_origin.distance(event_origin);
        if len > radius as f32 {
            return;
        }
        self.start_shake((1.0 - len / radius as f32).min(1.0), time);
    }

    /// `CG_ShakeCamera` offset added to the view origin (decays linearly to zero).
    #[must_use]
    pub fn shake_offset(&mut self, time: i32) -> Vec3 {
        if time > self.shake_time || self.shake_length <= 0.0 {
            self.shake_scale = 0.0;
            return Vec3::ZERO;
        }
        let x = (self.shake_time - time) as f32 / self.shake_length;
        let amp = x * 6.0 * self.shake_scale;
        Vec3::new(
            (PI * 8.0 * 13.0 + self.shake_phase).sin() * amp,
            (PI * 17.0 * x + self.shake_phase).sin() * amp,
            (PI * 7.0 * x + self.shake_phase).cos() * amp,
        )
    }
}
