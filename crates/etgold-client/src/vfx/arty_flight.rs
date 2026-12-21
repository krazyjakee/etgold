//! Visual flight paths for incoming Field Ops artillery shells (ETGold presentation layer).
//!
//! ET:Legacy drops every `WP_ARTY` bomb straight down from the sky brush above its target
//! (`artillerySpotterThink` -> `fire_missile`, `TR_LINEAR`, falling `(sky - ground) / 0.75`
//! units per second), so the shell pops out of the ceiling directly over the impact point.
//!
//! The client keeps the server trajectory for everything that matters (impact point and time,
//! sounds, explosion) and only changes where the shell model, its smoke trail and its light
//! are drawn: a ballistic arc from a battery far outside the map, behind the Field Ops who
//! called the strike, that lands on the server impact point at the server impact time. The
//! sky is drawn as a background, so the shell is seen coming in through open sky and is still
//! hidden behind solid walls and terrain.
//!
//! Everything here is id Tech 3 Z-up; callers convert at the render boundary.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::bg_public::{ET_MISSILE, ET_PLAYER};
use etgold_cgame::interp::bg_evaluate_trajectory;
use etgold_cgame::{CGameModule, InterpolatedEntity, WeaponId};
use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::ClipMap;
use etgold_physics::contents::{CONTENTS_MISSILECLIP, CONTENTS_SOLID};
use glam::{Vec2, Vec3};

use crate::bridge::ClientGameSession;
use crate::render::fog::MapCollision;

/// `WP_ARTY`.
pub const WP_ARTY: i32 = WeaponId::Artillery.as_i32();

/// `MASK_MISSILESHOT` against the static world (no bodies in the clip map).
const MASK_ARTY: u32 = CONTENTS_SOLID | CONTENTS_MISSILECLIP;
/// Fine trajectory sampling step while refining a non-linear impact (ms).
const IMPACT_STEP_MS: i32 = 16;
/// Coarse trajectory sampling step for non-linear impact search (ms).
const COARSE_IMPACT_STEP_MS: i32 = 64;
/// Longest fall searched for an impact (ms); the stock fall takes 750 ms.
const IMPACT_SEARCH_MS: i32 = 6000;
/// Shortest server fall worth bending (ms).
const MIN_FALL_MS: i32 = 150;

/// Horizontal distance from the impact point to where the visual arc starts (units). The arc
/// starts this far out and several thousand units up, well outside most maps.
pub const BATTERY_RANGE: f32 = 2400.0;
/// Descent angle at impact (degrees above the horizon).
pub const IMPACT_ANGLE_DEG: f32 = 62.0;
/// Descent angle where the visual arc starts (degrees above the horizon).
pub const ENTRY_ANGLE_DEG: f32 = 45.0;
/// Per-shell spread of the approach bearing (degrees, +/-).
const BEARING_SPREAD_DEG: f32 = 7.0;
/// How long a caller keeps the same battery bearing (ms): covers a whole strike.
const BATTERY_HOLD_MS: i32 = 20_000;
/// Callers closer than this to the impact (horizontally) give no usable bearing.
const MIN_CALLER_DIST: f32 = 96.0;

/// Whether `state` is an artillery shell still in flight (a candidate for a bent path).
#[must_use]
pub fn is_falling_arty(e_type: i32, weapon: i32, state: &EntityState) -> bool {
    e_type == ET_MISSILE
        && weapon == WP_ARTY
        && state.pos.tr_type != TrajectoryType::Stationary
        && state.pos.tr_delta.z < 0.0
}

/// Ballistic visual arc of one shell, ending at the server impact point and time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArtyPath {
    /// Trajectory key (`pos.trTime`, `pos.trBase`): entity slots are reused.
    tr_time: i32,
    tr_base: Vec3,
    /// Server impact point and time.
    pub impact: Vec3,
    pub impact_ms: i32,
    /// When the visual arc starts (the server spawn time).
    pub start_ms: i32,
    /// Unit horizontal direction from the impact toward the battery.
    away: Vec2,
    /// Horizontal length of the arc.
    range: f32,
    /// Height above the impact at horizontal distance `x`: `a * x^2 + b * x`.
    a: f32,
    b: f32,
}

impl ArtyPath {
    /// Arc of a shell landing on `impact` at `impact_ms`, flying from `start_ms` and coming in
    /// from horizontal direction `away` (impact -> battery).
    #[must_use]
    pub fn new(tr: &Trajectory, impact: Vec3, impact_ms: i32, start_ms: i32, away: Vec2) -> Self {
        let range = BATTERY_RANGE;
        let b = IMPACT_ANGLE_DEG.to_radians().tan();
        let a = (ENTRY_ANGLE_DEG.to_radians().tan() - b) / (2.0 * range);
        Self {
            tr_time: tr.tr_time,
            tr_base: tr.tr_base,
            impact,
            impact_ms,
            start_ms,
            away: away.normalize_or(Vec2::X),
            range,
            a,
            b,
        }
    }

    /// Whether this path was built for trajectory `tr`.
    #[must_use]
    pub fn matches(&self, tr: &Trajectory) -> bool {
        self.tr_time == tr.tr_time && self.tr_base == tr.tr_base
    }

    /// Visual position and velocity (units / second) at `t_ms` (clamped to the arc).
    #[must_use]
    pub fn eval(&self, t_ms: f32) -> (Vec3, Vec3) {
        let dur = (self.impact_ms - self.start_ms).max(1) as f32;
        let u = ((t_ms - self.start_ms as f32) / dur).clamp(0.0, 1.0);
        let x = self.range * (1.0 - u);
        let h = self.a * x * x + self.b * x;
        let pos = self.impact + (self.away * x).extend(h);
        // Constant horizontal speed toward the impact; the slope steepens on the way down.
        let dx = -self.range / dur * 1000.0;
        let dh = (2.0 * self.a * x + self.b) * dx;
        (pos, (self.away * dx).extend(dh))
    }
}

/// Where a shell on `tr` hits the world: `(point, server time in ms)`.
#[must_use]
pub fn predict_impact(tr: &Trajectory, clip: &ClipMap) -> Option<(Vec3, i32)> {
    let start = bg_evaluate_trajectory(tr, tr.tr_time);
    if !start.is_finite() {
        return None;
    }

    // Fast path for stock `TR_LINEAR` artillery shells: one straight trace covers the full search
    // window instead of hundreds of 16 ms substeps (fall back only if the spawn sits inside solid).
    if tr.tr_type == TrajectoryType::Linear {
        let end = bg_evaluate_trajectory(tr, tr.tr_time + IMPACT_SEARCH_MS);
        if end.is_finite() {
            let trace = clip.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_ARTY);
            if !trace.start_solid {
                return (trace.fraction < 1.0).then(|| {
                    let hit_ms =
                        tr.tr_time + (trace.fraction * IMPACT_SEARCH_MS as f32).round() as i32;
                    (trace.end_pos, hit_ms)
                });
            }
        }
    }

    let mut prev = start;
    let mut t = tr.tr_time;
    while t - tr.tr_time < IMPACT_SEARCH_MS {
        let coarse_next = (t + COARSE_IMPACT_STEP_MS).min(tr.tr_time + IMPACT_SEARCH_MS);
        let coarse_cur = bg_evaluate_trajectory(tr, coarse_next);
        if !coarse_cur.is_finite() {
            return None;
        }
        let coarse_trace = clip.box_trace(prev, coarse_cur, Vec3::ZERO, Vec3::ZERO, 0, MASK_ARTY);
        if coarse_trace.start_solid || coarse_trace.fraction < 1.0 {
            let mut sub_prev = prev;
            let mut sub_t = t;
            while sub_t < coarse_next {
                let sub_next = (sub_t + IMPACT_STEP_MS).min(coarse_next);
                let sub_cur = bg_evaluate_trajectory(tr, sub_next);
                if !sub_cur.is_finite() {
                    return None;
                }
                let step_ms = sub_next - sub_t;
                let trace = clip.box_trace(sub_prev, sub_cur, Vec3::ZERO, Vec3::ZERO, 0, MASK_ARTY);
                if !trace.start_solid && trace.fraction < 1.0 {
                    let hit_ms = sub_t + (trace.fraction * step_ms as f32).round() as i32;
                    return Some((trace.end_pos, hit_ms));
                }
                sub_prev = sub_cur;
                sub_t = sub_next;
            }
        }
        prev = coarse_cur;
        t = coarse_next;
    }
    None
}

/// Stable pseudo-random bearing (radians) for `seed` when the caller can't be located.
fn hashed_bearing(seed: u32) -> f32 {
    let h = seed.wrapping_mul(0x9E37_79B9).rotate_left(13) ^ 0x85EB_CA6B;
    let h = h.wrapping_mul(0xC2B2_AE35);
    (h >> 8) as f32 / (1u32 << 24) as f32 * std::f32::consts::TAU
}

/// Per-shell bearing offset (radians) so a strike's shells don't share one line.
fn shell_spread(number: i32, tr_time: i32) -> f32 {
    let seed = (number as u32).wrapping_mul(0x27D4_EB2D) ^ tr_time as u32;
    (hashed_bearing(seed) / std::f32::consts::TAU * 2.0 - 1.0) * BEARING_SPREAD_DEG.to_radians()
}

/// State of one tracked shell.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Flight {
    /// Bent onto a visual arc.
    Arc(ArtyPath),
    /// Drawn where the server puts it (no impact found or no map collision).
    Plain { tr_time: i32, tr_base: Vec3 },
}

/// Visual arcs of the artillery shells currently in flight, keyed by entity number.
#[derive(Resource, Debug, Default)]
pub struct ArtyFlights {
    flights: HashMap<i32, Flight>,
    /// Battery bearing (impact -> battery, unit) and last use of each calling client.
    batteries: HashMap<i32, (Vec2, i32)>,
    /// Reusable scratch buffer of active artillery entity numbers seen during [`Self::update`].
    seen_scratch: Vec<i32>,
}

/// What a renderer should do with a falling shell this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShellView {
    /// Draw it at this ET position, flying with this ET velocity (units / second).
    Arc { pos: Vec3, vel: Vec3 },
    /// Draw it at its server position.
    Plain,
    /// Not resolved yet (first frame after it appeared): don't draw it.
    Pending,
}

impl ArtyFlights {
    /// How to draw entity `number` (state `state`) at `t_ms`. Non-artillery entities are
    /// always [`ShellView::Plain`].
    #[must_use]
    pub fn view(
        &self,
        number: i32,
        e_type: i32,
        weapon: i32,
        state: &EntityState,
        t_ms: f32,
    ) -> ShellView {
        if !is_falling_arty(e_type, weapon, state) {
            return ShellView::Plain;
        }
        match self.flights.get(&number) {
            Some(Flight::Arc(path)) if path.matches(&state.pos) => {
                let (pos, vel) = path.eval(t_ms);
                ShellView::Arc { pos, vel }
            }
            Some(Flight::Plain { tr_time, tr_base })
                if *tr_time == state.pos.tr_time && *tr_base == state.pos.tr_base =>
            {
                ShellView::Plain
            }
            _ => ShellView::Pending,
        }
    }

    /// [`Self::view`] for an interpolated entity.
    #[must_use]
    pub fn view_entity(&self, ent: &InterpolatedEntity, t_ms: f32) -> ShellView {
        self.view(ent.number, ent.e_type, ent.weapon, &ent.state, t_ms)
    }

    /// Battery bearing for `caller`, reusing the strike's bearing while it lasts.
    fn battery(
        &mut self,
        caller: i32,
        team: i32,
        impact: Vec3,
        caller_pos: Option<Vec3>,
        now_ms: i32,
    ) -> Vec2 {
        if let Some((dir, last)) = self.batteries.get_mut(&caller)
            && now_ms.wrapping_sub(*last) < BATTERY_HOLD_MS
        {
            *last = now_ms;
            return *dir;
        }
        let dir = caller_pos
            .map(|p| (p - impact).truncate())
            .filter(|d| d.is_finite() && d.length() > MIN_CALLER_DIST)
            .map_or_else(
                || Vec2::from_angle(hashed_bearing(((caller as u32) << 2) | (team as u32 & 3))),
                Vec2::normalize,
            );
        self.batteries.insert(caller, (dir, now_ms));
        dir
    }

    /// Tracks the shells in `ents`, building arcs for new ones and dropping finished ones.
    pub fn update(
        &mut self,
        ents: &[InterpolatedEntity],
        local: Option<(i32, Vec3)>,
        clip: Option<&ClipMap>,
        now_ms: i32,
    ) {
        let mut seen = std::mem::take(&mut self.seen_scratch);
        seen.clear();
        for ent in ents {
            if !is_falling_arty(ent.e_type, ent.weapon, &ent.state) {
                continue;
            }
            seen.push(ent.number);
            let tr = &ent.state.pos;
            let known = match self.flights.get(&ent.number) {
                Some(Flight::Arc(p)) => p.matches(tr),
                Some(Flight::Plain { tr_time, tr_base }) => {
                    *tr_time == tr.tr_time && *tr_base == tr.tr_base
                }
                None => false,
            };
            if known {
                continue;
            }
            let plain = Flight::Plain {
                tr_time: tr.tr_time,
                tr_base: tr.tr_base,
            };
            let impact = clip
                .and_then(|c| predict_impact(tr, c))
                .filter(|&(_, ms)| ms - tr.tr_time >= MIN_FALL_MS);
            let Some((impact, impact_ms)) = impact else {
                self.flights.insert(ent.number, plain);
                continue;
            };
            let caller = ent.state.client_num;
            let caller_pos = match local {
                Some((num, origin)) if num == caller => Some(origin),
                _ => ents
                    .binary_search_by_key(&caller, |e| e.number)
                    .ok()
                    .map(|idx| &ents[idx])
                    .filter(|e| e.e_type == ET_PLAYER)
                    .map(|e| e.origin),
            };
            let base = self.battery(caller, ent.team_num, impact, caller_pos, now_ms);
            let away = Vec2::from_angle(shell_spread(ent.number, tr.tr_time)).rotate(base);
            let path = ArtyPath::new(tr, impact, impact_ms, tr.tr_time, away);
            self.flights.insert(ent.number, Flight::Arc(path));
        }
        self.flights.retain(|num, _| seen.contains(num));
        self.seen_scratch = seen;
        self.batteries
            .retain(|_, (_, last)| now_ms.wrapping_sub(*last) < BATTERY_HOLD_MS);
    }

    /// Forgets every shell (disconnect / map change).
    pub fn clear(&mut self) {
        self.flights.clear();
        self.batteries.clear();
        self.seen_scratch.clear();
    }
}

/// `Update`: resolves the visual arcs of new artillery shells before anything draws them.
pub fn update_arty_flights_system(
    session: Option<Res<ClientGameSession>>,
    collision: Option<Res<MapCollision>>,
    mut flights: ResMut<ArtyFlights>,
) {
    let Some(session) = session.as_deref().filter(|s| s.is_connected()) else {
        if !flights.flights.is_empty() || !flights.batteries.is_empty() {
            flights.clear();
        }
        return;
    };
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    let ps = session.cgame.prediction.predicted_player_state();
    let now = session.cgame.interpolator.cg_time();
    let ents = session.cgame.interpolated_entities();
    if flights.flights.is_empty() && !ents.iter().any(|e| e.weapon == WP_ARTY) {
        return;
    }
    flights.update(ents, Some((ps.client_num, ps.origin)), clip, now);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn falling(base: Vec3, ground: f32, tr_time: i32) -> Trajectory {
        Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_time,
            tr_base: base,
            tr_delta: Vec3::new(0.0, 0.0, (ground - base.z) / 0.75),
            ..Default::default()
        }
    }

    #[test]
    fn arc_lands_on_the_impact_point_at_the_impact_time() {
        let tr = falling(Vec3::new(100.0, 200.0, 1500.0), 0.0, 10_000);
        let impact = Vec3::new(100.0, 200.0, 0.0);
        let path = ArtyPath::new(&tr, impact, 10_750, 10_000, Vec2::X);
        let (end, vel) = path.eval(10_750.0);
        let dir = vel.normalize();
        assert!(end.distance(impact) < 1e-3);
        // A fast shell: thousands of units per second.
        assert!(vel.length() > 3000.0, "{}", vel.length());
        // Coming down and toward the impact (from +X).
        assert!(dir.z < 0.0 && dir.x < 0.0);
        let steep = (-dir.z).atan2(-dir.x).to_degrees();
        assert!((steep - IMPACT_ANGLE_DEG).abs() < 0.5, "{steep}");
        // Starts far out and high above the target.
        let (start, _) = path.eval(10_000.0);
        assert!((start.x - (100.0 + BATTERY_RANGE)).abs() < 1e-2);
        assert!(start.z > 2000.0);
        // Monotonic descent toward the target.
        let (mid, _) = path.eval(10_375.0);
        assert!(mid.z < start.z && mid.z > end.z && mid.x < start.x && mid.x > end.x);
        // Clamped after impact.
        assert!(path.eval(11_000.0).0.distance(impact) < 1e-3);
    }

    #[test]
    fn falling_arty_detection() {
        let mut s = EntityState {
            pos: falling(Vec3::new(0.0, 0.0, 1000.0), 0.0, 0),
            ..EntityState::default()
        };
        assert!(is_falling_arty(ET_MISSILE, WP_ARTY, &s));
        assert!(!is_falling_arty(ET_MISSILE, 16, &s));
        s.pos.tr_type = TrajectoryType::Stationary;
        assert!(!is_falling_arty(ET_MISSILE, WP_ARTY, &s));
    }

    #[test]
    fn battery_bearing_points_at_the_caller_and_holds_for_the_strike() {
        let mut f = ArtyFlights::default();
        let impact = Vec3::ZERO;
        let d = f.battery(3, 2, impact, Some(Vec3::new(0.0, 500.0, 0.0)), 1000);
        assert!(d.distance(Vec2::Y) < 1e-4);
        // The caller moved, but the same strike keeps its battery.
        let d2 = f.battery(3, 2, impact, Some(Vec3::new(500.0, 0.0, 0.0)), 5000);
        assert_eq!(d, d2);
        // Unknown caller: a stable hashed bearing.
        let h1 = f.battery(7, 1, impact, None, 1000);
        let h2 = ArtyFlights::default().battery(7, 1, impact, None, 1000);
        assert!(h1.distance(h2) < 1e-6 && (h1.length() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn view_is_pending_until_resolved_and_plain_without_collision() {
        let mut f = ArtyFlights::default();
        let s = EntityState {
            pos: falling(Vec3::new(0.0, 0.0, 1000.0), 0.0, 0),
            ..EntityState::default()
        };
        assert_eq!(f.view(40, ET_MISSILE, WP_ARTY, &s, 0.0), ShellView::Pending);
        let ent = InterpolatedEntity {
            number: 40,
            e_type: ET_MISSILE,
            e_flags: 0,
            origin: s.pos.tr_base,
            angles: Vec3::ZERO,
            velocity: s.pos.tr_delta,
            inline_model_index: None,
            model_index: 0,
            weapon: WP_ARTY,
            client_num: 0,
            team_num: 0,
            teleported: false,
            state: s,
        };
        f.update(&[ent], None, None, 0);
        assert_eq!(f.view(40, ET_MISSILE, WP_ARTY, &s, 0.0), ShellView::Plain);
        // Gone from the snapshot: forgotten.
        f.update(&[], None, None, 100);
        assert_eq!(f.view(40, ET_MISSILE, WP_ARTY, &s, 0.0), ShellView::Pending);
    }
}
