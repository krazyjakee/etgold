//! Player-vs-player solidity for the Native host (#176, parity C-48).
//!
//! Stock ET links every living client as `CONTENTS_BODY` (`ClientSpawn`) and runs `Pmove` with
//! `MASK_PLAYERSOLID`, so players can't walk through each other and a medic stops beside the
//! patient. The Native host keeps player bodies out of the shared [`CollisionWorld`] on purpose:
//! linked there, every `MASK_SHOT` / `MASK_MISSILESHOT` trace (hitscan ahead of the antilag hitbox
//! pass, projectiles, splash and sky checks) and every `vmove` hull trace would stop on the live,
//! un-rewound player box, and tanks could no longer push players (#170). Instead the other
//! players' boxes are added to each player's own `pmove` traces through [`PlayerSolidPmoveWorld`].
//!
//! Players who already overlap (stacked spawn points, a revive on top of the medic) are not solid
//! to each other until they separate, matching ET's `StuckInClient` / `WolfReviveBbox`, which keep
//! a stuck client `CONTENTS_CORPSE` until it is clear.
//!
//! [`CollisionWorld`]: etgold_physics::CollisionWorld

use etgold_physics::{CONTENTS_BODY, ClipMap, PmFlags, PmType, PmoveWorld, TraceResult};
use glam::Vec3;

use super::{DensePlayerMap, NativeVehicleGameHost};
use crate::config::NATIVE_MAX_CLIENTS;
use crate::vehicles::player::NativePlayer;

/// Base search radius (units) for bodies that can block one `pmove` command.
const BODY_QUERY_RADIUS: f32 = 192.0;

/// Longest command (seconds) one `pmove` call may simulate, scaling the search radius by speed.
const BODY_QUERY_CMD_SECONDS: f32 = 0.25;

/// A living player's collision box (`r.currentOrigin`, `r.mins`, `r.maxs`, `CONTENTS_BODY`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct PlayerBody {
    pub entity_num: i32,
    pub origin: Vec3,
    pub mins: Vec3,
    pub maxs: Vec3,
}

/// Whether `p` has a solid body: alive, on foot (seated crew ride inside the hull) and not a
/// spectator or limbo player. Corpses are `CONTENTS_CORPSE` in ET, which `MASK_PLAYERSOLID` skips.
pub(in crate::vehicles) fn has_solid_body(p: &NativePlayer) -> bool {
    !p.spectator
        && p.health > 0
        && p.seat.is_none()
        && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
        && !matches!(
            p.pm_ps.pm_type,
            PmType::Dead | PmType::Spectator | PmType::Noclip
        )
        && p.pm_ps.origin.is_finite()
        && p.pm_ps.mins.is_finite()
        && p.pm_ps.maxs.is_finite()
}

/// Populate `out` with solid bodies of every player except `mover_num` within reach of a mover at
/// `origin` moving at `velocity`. The live, stance-aware `pm_ps.mins/maxs` are used (crouch /
/// prone / standing) and `out`'s existing allocation is reused.
#[cfg(test)]
fn collect_solid_bodies_into<'a>(
    players: impl IntoIterator<Item = (i32, &'a NativePlayer)>,
    mover_num: i32,
    origin: Vec3,
    velocity: Vec3,
    out: &mut Vec<PlayerBody>,
) {
    out.clear();
    if !origin.is_finite() {
        return;
    }
    let speed = if velocity.is_finite() {
        velocity.length()
    } else {
        0.0
    };
    let radius = BODY_QUERY_RADIUS + speed * BODY_QUERY_CMD_SECONDS;
    let radius_sq = radius * radius;
    out.extend(
        players
            .into_iter()
            .filter(|&(num, p)| {
                num != mover_num
                    && has_solid_body(p)
                    && p.pm_ps.origin.distance_squared(origin) <= radius_sq
            })
            .map(|(num, p)| PlayerBody {
                entity_num: num,
                origin: p.pm_ps.origin,
                mins: p.pm_ps.mins,
                maxs: p.pm_ps.maxs,
            }),
    );
}

/// Compact, L1-resident X-sorted cache of living on-foot player bodies rebuilt at most once per
/// server tick and kept sorted via insertion-sort updates after each `pmove`, enabling
/// `O(log N + K)` X-range sweeps on every incoming 60–125 Hz usercmd.
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct PlayerSolidCache {
    valid_frame: Option<i32>,
    player_count: usize,
    bodies: Vec<PlayerBody>,
    slot_index: [u16; NATIVE_MAX_CLIENTS],
}

impl Default for PlayerSolidCache {
    fn default() -> Self {
        Self {
            valid_frame: None,
            player_count: 0,
            bodies: Vec::new(),
            slot_index: [u16::MAX; NATIVE_MAX_CLIENTS],
        }
    }
}

impl PlayerSolidCache {
    #[inline]
    pub(in crate::vehicles) fn invalidate(&mut self) {
        self.valid_frame = None;
    }

    #[inline]
    fn set_slot_index(&mut self, entity_num: i32, idx: usize) {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < self.slot_index.len()
            && idx < usize::from(u16::MAX)
        {
            self.slot_index[slot] = idx as u16;
        }
    }

    /// Re-establish ascending `origin.x` order for the entry at `idx` using insertion-sort swaps
    /// (`O(1)` when a player's `pmove` step didn't cross another player's X coordinate).
    fn restore_sorted_pos(&mut self, mut idx: usize) {
        while idx > 0 && self.bodies[idx].origin.x < self.bodies[idx - 1].origin.x {
            self.bodies.swap(idx, idx - 1);
            let moved_right = self.bodies[idx].entity_num;
            let moved_left = self.bodies[idx - 1].entity_num;
            self.set_slot_index(moved_right, idx);
            self.set_slot_index(moved_left, idx - 1);
            idx -= 1;
        }
        while idx + 1 < self.bodies.len()
            && self.bodies[idx].origin.x > self.bodies[idx + 1].origin.x
        {
            self.bodies.swap(idx, idx + 1);
            let moved_left = self.bodies[idx].entity_num;
            let moved_right = self.bodies[idx + 1].entity_num;
            self.set_slot_index(moved_left, idx);
            self.set_slot_index(moved_right, idx + 1);
            idx += 1;
        }
    }

    fn rebuild(&mut self, players: &DensePlayerMap, frame_time: i32) {
        self.bodies.clear();
        self.slot_index.fill(u16::MAX);
        for (&num, p) in players {
            if !has_solid_body(p) {
                continue;
            }
            self.bodies.push(PlayerBody {
                entity_num: num,
                origin: p.pm_ps.origin,
                mins: p.pm_ps.mins,
                maxs: p.pm_ps.maxs,
            });
        }
        self.bodies
            .sort_by(|a, b| a.origin.x.total_cmp(&b.origin.x));
        for (idx, body) in self.bodies.iter().enumerate() {
            if let Ok(slot) = usize::try_from(body.entity_num)
                && slot < self.slot_index.len()
                && idx < usize::from(u16::MAX)
            {
                self.slot_index[slot] = idx as u16;
            }
        }
        self.valid_frame = Some(frame_time);
        self.player_count = players.len();
    }

    fn update_player(&mut self, client_num: i32, player: &NativePlayer) {
        if self.valid_frame.is_none() {
            return;
        }
        let Ok(slot) = usize::try_from(client_num) else {
            self.invalidate();
            return;
        };
        if slot >= self.slot_index.len() {
            self.invalidate();
            return;
        }
        let existing = self.slot_index[slot];
        if has_solid_body(player) {
            let body = PlayerBody {
                entity_num: client_num,
                origin: player.pm_ps.origin,
                mins: player.pm_ps.mins,
                maxs: player.pm_ps.maxs,
            };
            if existing != u16::MAX {
                let idx = usize::from(existing);
                self.bodies[idx] = body;
                self.restore_sorted_pos(idx);
            } else {
                let idx = self.bodies.len();
                if idx < usize::from(u16::MAX) {
                    self.bodies.push(body);
                    self.slot_index[slot] = idx as u16;
                    self.restore_sorted_pos(idx);
                } else {
                    self.invalidate();
                }
            }
        } else if existing != u16::MAX {
            let idx = usize::from(existing);
            self.slot_index[slot] = u16::MAX;
            self.bodies.remove(idx);
            for shifted_idx in idx..self.bodies.len() {
                let shifted_num = self.bodies[shifted_idx].entity_num;
                if let Ok(shifted_slot) = usize::try_from(shifted_num)
                    && shifted_slot < self.slot_index.len()
                {
                    self.slot_index[shifted_slot] = shifted_idx as u16;
                } else {
                    self.invalidate();
                    return;
                }
            }
        }
    }

    fn collect_near(
        &self,
        mover_num: i32,
        origin: Vec3,
        velocity: Vec3,
        out: &mut Vec<PlayerBody>,
    ) {
        out.clear();
        if !origin.is_finite() || self.bodies.is_empty() {
            return;
        }
        let speed = if velocity.is_finite() {
            velocity.length()
        } else {
            0.0
        };
        let radius = BODY_QUERY_RADIUS + speed * BODY_QUERY_CMD_SECONDS;
        let radius_sq = radius * radius;
        let min_x = origin.x - radius;
        let max_x = origin.x + radius;
        let start = self.bodies.partition_point(|b| b.origin.x < min_x);
        for &body in &self.bodies[start..] {
            if body.origin.x > max_x {
                break;
            }
            if body.entity_num != mover_num && body.origin.distance_squared(origin) <= radius_sq {
                out.push(body);
            }
        }
    }
}

impl NativeVehicleGameHost {
    /// Populate `out` using the L1-resident [`PlayerSolidCache`] (rebuilt at most once per server
    /// tick), avoiding per-usercmd `HashMap` scans of all players.
    pub(in crate::vehicles) fn collect_solid_player_bodies_cached(
        &mut self,
        client_num: i32,
        out: &mut Vec<PlayerBody>,
    ) {
        let Some((origin, velocity)) = self
            .players
            .get(&client_num)
            .map(|p| (p.pm_ps.origin, p.pm_ps.velocity))
        else {
            out.clear();
            return;
        };
        if self.solid_cache.valid_frame != Some(self.last_frame_time)
            || self.solid_cache.player_count != self.players.len()
        {
            self.solid_cache
                .rebuild(&self.players, self.last_frame_time);
        }
        self.solid_cache
            .collect_near(client_num, origin, velocity, out);
    }

    /// Update a single player's cached solid body in `O(1)` after `pmove`.
    pub(in crate::vehicles) fn sync_solid_player_cache(&mut self, client_num: i32) {
        if let Some(player) = self.players.get(&client_num) {
            self.solid_cache.update_player(client_num, player);
        } else {
            self.solid_cache.invalidate();
        }
    }

    /// Populate `out` with other players' solid bodies that can block `client_num`'s next `pmove`,
    /// for [`PlayerSolidPmoveWorld`]. Clears `out` when `client_num` is unknown.
    #[cfg(test)]
    pub(in crate::vehicles) fn collect_solid_player_bodies(
        &self,
        client_num: i32,
        out: &mut Vec<PlayerBody>,
    ) {
        let Some(mover) = self.players.get(&client_num) else {
            out.clear();
            return;
        };
        collect_solid_bodies_into(
            self.players.iter().map(|(&num, p)| (num, p)),
            client_num,
            mover.pm_ps.origin,
            mover.pm_ps.velocity,
            out,
        );
    }

    /// Other players' solid bodies that can block `client_num`'s next `pmove`, for
    /// [`PlayerSolidPmoveWorld`]. Empty when `client_num` is unknown.
    #[cfg(test)]
    pub(in crate::vehicles) fn solid_player_bodies(&self, client_num: i32) -> Vec<PlayerBody> {
        let mut bodies = Vec::new();
        self.collect_solid_player_bodies(client_num, &mut bodies);
        bodies
    }
}

/// [`PmoveWorld`] adding other players' `CONTENTS_BODY` boxes to an inner world's traces whenever
/// the trace mask includes `CONTENTS_BODY` (`MASK_PLAYERSOLID`, the living player's `pm.tracemask`;
/// `pmove` already drops it for dead and spectating players).
pub(in crate::vehicles) struct PlayerSolidPmoveWorld<'a, W: ?Sized> {
    inner: &'a W,
    bodies: &'a [PlayerBody],
}

impl<'a, W: PmoveWorld + ?Sized> PlayerSolidPmoveWorld<'a, W> {
    pub(in crate::vehicles) fn new(inner: &'a W, bodies: &'a [PlayerBody]) -> Self {
        Self { inner, bodies }
    }
}

impl<W: PmoveWorld + ?Sized> PmoveWorld for PlayerSolidPmoveWorld<'_, W> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        let mut best = self.inner.trace(start, end, mins, maxs, content_mask);
        if (content_mask & CONTENTS_BODY) == 0
            || self.bodies.is_empty()
            || best.all_solid
            || best.fraction == 0.0
        {
            return best;
        }
        clip_to_bodies(&mut best, self.bodies, start, end, mins, maxs);
        best
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.inner.point_contents(point)
    }
}

/// `SV_ClipMoveToEntities` against player bodies: sweep the capsule fitted to `[mins, maxs]`
/// (ET's `trap_TraceCapsule` for `pm.trace`) against each body box and keep the nearest hit.
fn clip_to_bodies(
    best: &mut TraceResult,
    bodies: &[PlayerBody],
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
) {
    // Conservative sweep bounds: the fitted capsule never leaves `[mins, maxs]`.
    let sweep_min = start.min(end) + mins.min(maxs) - Vec3::ONE;
    let sweep_max = start.max(end) + mins.max(maxs) + Vec3::ONE;
    for body in bodies {
        let body_min = body.origin + body.mins;
        let body_max = body.origin + body.maxs;
        if sweep_max.x < body_min.x
            || sweep_min.x > body_max.x
            || sweep_max.y < body_min.y
            || sweep_min.y > body_max.y
            || sweep_max.z < body_min.z
            || sweep_min.z > body_max.z
        {
            continue;
        }
        let mut candidate = ClipMap::trace_temp_box_capsule(
            start,
            end,
            mins,
            maxs,
            body.origin,
            body.mins,
            body.maxs,
            CONTENTS_BODY,
        );
        // Already inside this body: the two aren't solid to each other until they separate
        // (`StuckInClient` -> `CONTENTS_CORPSE` -> `WolfReviveBbox`), so stacked players walk
        // apart instead of sticking.
        if candidate.start_solid || candidate.all_solid {
            continue;
        }
        if candidate.fraction < best.fraction {
            candidate.entity_num = body.entity_num;
            candidate.start_solid = best.start_solid;
            *best = candidate;
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::PlayerState;
    use etgold_physics::{
        PmoveConfig, PmoveInput, PmovePlayerState, STAND_MAXS, STAND_MINS, pmove,
    };

    use super::*;
    use crate::interest::EntityTeam;

    fn air_player(origin: Vec3, velocity: Vec3) -> PmovePlayerState {
        PmovePlayerState {
            origin,
            velocity,
            ..PmovePlayerState::default()
        }
    }

    fn config() -> PmoveConfig {
        PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        }
    }

    fn body(entity_num: i32, origin: Vec3) -> PlayerBody {
        PlayerBody {
            entity_num,
            origin,
            mins: STAND_MINS,
            maxs: STAND_MAXS,
        }
    }

    /// Fly `ps` for `ticks` 8 ms commands with no input against `bodies` in an empty world.
    fn fly(ps: &mut PmovePlayerState, bodies: &[PlayerBody], ticks: i32) {
        let world = ClipMap::empty();
        let cfg = config();
        for tick in 1..=ticks {
            let input = PmoveInput {
                server_time: tick * 8,
                ..PmoveInput::default()
            };
            pmove(
                ps,
                &input,
                &PlayerSolidPmoveWorld::new(&world, bodies),
                &cfg,
            );
        }
    }

    #[test]
    fn a_player_running_into_another_stops_at_its_body() {
        let other = body(3, Vec3::new(40.0, 0.0, 1000.0));

        let mut blocked = air_player(Vec3::new(-20.0, 0.0, 1000.0), Vec3::new(300.0, 0.0, 0.0));
        fly(&mut blocked, &[other], 50);
        // Two 30-unit-wide boxes: centres stay at least 30 apart.
        assert!(
            blocked.origin.x <= other.origin.x - 30.0 + 0.5,
            "mover must stop at the other player's body, got x={}",
            blocked.origin.x
        );
        assert!(
            blocked.origin.x > 0.0,
            "mover must still move up to the body"
        );

        // Same move with no bodies flies straight through the spot.
        let mut free = air_player(Vec3::new(-20.0, 0.0, 1000.0), Vec3::new(300.0, 0.0, 0.0));
        fly(&mut free, &[], 50);
        assert!(free.origin.x > other.origin.x + 30.0);
    }

    #[test]
    fn overlapping_players_are_not_stuck_in_each_other() {
        // Spawned on the same spot: neither is solid to the other until they separate.
        let other = body(4, Vec3::new(10.0, 0.0, 1000.0));
        let mut ps = air_player(Vec3::new(0.0, 0.0, 1000.0), Vec3::new(-300.0, 0.0, 0.0));
        fly(&mut ps, &[other], 25);
        assert!(
            ps.origin.x < -40.0,
            "stacked player must move apart, got x={}",
            ps.origin.x
        );
        assert!(ps.velocity.x < -250.0, "stacked player must not be blocked");
    }

    #[test]
    fn bodies_only_block_masks_with_contents_body() {
        let world = ClipMap::empty();
        let bodies = [body(2, Vec3::new(50.0, 0.0, 0.0))];
        let solid = PlayerSolidPmoveWorld::new(&world, &bodies);
        let (start, end) = (Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0));
        let hit = solid.trace(start, end, STAND_MINS, STAND_MAXS, CONTENTS_BODY);
        assert!(hit.fraction < 1.0);
        assert_eq!(hit.entity_num, 2);
        assert_eq!(hit.contents, CONTENTS_BODY);
        let through = solid.trace(start, end, STAND_MINS, STAND_MAXS, !CONTENTS_BODY);
        assert!((through.fraction - 1.0).abs() < f32::EPSILON);
    }

    fn native(team: EntityTeam, origin: Vec3) -> NativePlayer {
        NativePlayer::new(
            PmovePlayerState {
                origin,
                ..PmovePlayerState::default()
            },
            PlayerState::default(),
            team,
            0,
            Vec3::ZERO,
        )
    }

    #[test]
    fn only_living_on_foot_players_near_the_mover_are_solid() {
        let mut host = NativeVehicleGameHost::new();
        host.players.insert(0, native(EntityTeam::Axis, Vec3::ZERO));
        host.players
            .insert(1, native(EntityTeam::Allies, Vec3::new(40.0, 0.0, 0.0)));
        let mut dead = native(EntityTeam::Axis, Vec3::new(0.0, 40.0, 0.0));
        dead.health = 0;
        host.players.insert(2, dead);
        let mut spectator = native(EntityTeam::Neutral, Vec3::new(-40.0, 0.0, 0.0));
        spectator.spectator = true;
        host.players.insert(3, spectator);
        let mut seated = native(EntityTeam::Axis, Vec3::new(0.0, -40.0, 0.0));
        seated.seat = Some(etgold_net::PlayerVehicleSeat {
            vehicle_entity_num: 100,
            seat_index: 0,
        });
        host.players.insert(4, seated);
        let mut limbo = native(EntityTeam::Allies, Vec3::new(20.0, 20.0, 0.0));
        limbo.pm_ps.pm_flags.insert(PmFlags::LIMBO);
        host.players.insert(5, limbo);
        host.players
            .insert(6, native(EntityTeam::Axis, Vec3::new(5_000.0, 0.0, 0.0)));
        let mut crouched = native(EntityTeam::Axis, Vec3::new(-20.0, -20.0, 0.0));
        crouched.pm_ps.maxs.z = 24.0;
        host.players.insert(7, crouched);

        let mut bodies = host.solid_player_bodies(0);
        bodies.sort_by_key(|b| b.entity_num);
        let nums: Vec<i32> = bodies.iter().map(|b| b.entity_num).collect();
        assert_eq!(
            nums,
            vec![1, 7],
            "teammates and enemies alike; never self, dead or seated"
        );
        assert!(
            (bodies[1].maxs.z - 24.0).abs() < f32::EPSILON,
            "stance-aware box"
        );
        assert!(host.solid_player_bodies(99).is_empty());
    }
}
