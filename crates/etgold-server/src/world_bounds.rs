//! Server-side playable-area boundary enforcement for open `.egw` worlds (#150).
//!
//! Parses `egw_bounds_*` metadata written to `worldspawn` by `etgold-modkit` (zero breaking
//! changes to the `.egw` manifest format) and enforces out-of-bounds return-to-battlefield
//! countdowns for both on-foot players (`bg_pmove`) and drivable vehicles (`bg_vmove`).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`).

use std::collections::{BTreeMap, BTreeSet};

use etgold_bsp::parse_entities;
use glam::Vec3;

/// `worldspawn` key storing the boundary mode (`"clip_wall"`, `"out_of_bounds"`, or `"both"`).
pub const WORLDSPAWN_BOUNDS_MODE_KEY: &str = "egw_bounds_mode";
/// `worldspawn` key storing playable XY minimum coordinates (`"min_x min_y"`).
pub const WORLDSPAWN_BOUNDS_MINS_KEY: &str = "egw_bounds_mins";
/// `worldspawn` key storing playable XY maximum coordinates (`"max_x max_y"`).
pub const WORLDSPAWN_BOUNDS_MAXS_KEY: &str = "egw_bounds_maxs";
/// `worldspawn` key storing the return-to-battlefield grace period in seconds.
pub const WORLDSPAWN_BOUNDS_RETURN_SECS_KEY: &str = "egw_bounds_return_secs";

/// Default return-to-battlefield grace period (seconds) when `egw_bounds_return_secs` is omitted.
pub const DEFAULT_RETURN_TIMEOUT_SECS: f32 = 10.0;
/// Minimum clamped return-to-battlefield grace period (seconds).
pub const MIN_RETURN_TIMEOUT_SECS: f32 = 0.5;
/// Maximum clamped return-to-battlefield grace period (seconds).
pub const MAX_RETURN_TIMEOUT_SECS: f32 = 120.0;

/// Boundary enforcement strategy parsed from `worldspawn.egw_bounds_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorldBoundsEnforcementMode {
    /// Perimeter clip walls only (enforced by `CollisionWorld`; no server countdown).
    ClipWall,
    /// Soft return-to-battlefield countdown enforced by `etgold-server` (with optional outer
    /// terrain-edge safety clip walls).
    OutOfBounds,
    /// Combined soft out-of-bounds countdown at the inset rectangle + hard outer clip walls.
    Both,
}

impl WorldBoundsEnforcementMode {
    /// Parse a `worldspawn.egw_bounds_mode` string value.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "clip_wall" => Some(Self::ClipWall),
            "out_of_bounds" => Some(Self::OutOfBounds),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    /// Returns `true` when the server should run out-of-bounds countdown warnings and lethal
    /// enforcement.
    #[inline]
    #[must_use]
    pub const fn enforces_out_of_bounds(self) -> bool {
        matches!(self, Self::OutOfBounds | Self::Both)
    }

    /// Canonical lowercase `worldspawn` key value.
    #[inline]
    #[must_use]
    pub const fn as_worldspawn_str(self) -> &'static str {
        match self {
            Self::ClipWall => "clip_wall",
            Self::OutOfBounds => "out_of_bounds",
            Self::Both => "both",
        }
    }
}

/// Parsed playable-area boundary policy for the currently loaded `.egw` map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldBoundsPolicy {
    /// Active enforcement mode.
    pub mode: WorldBoundsEnforcementMode,
    /// Playable XY minimum corner `[min_x, min_y]` in Z-up Quake units.
    pub mins_xy: [f32; 2],
    /// Playable XY maximum corner `[max_x, max_y]` in Z-up Quake units.
    pub maxs_xy: [f32; 2],
    /// Return-to-battlefield grace period in milliseconds (`>= 500`).
    pub return_timeout_ms: i32,
}

fn parse_xy_pair(raw: &str) -> Option<[f32; 2]> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    if parts.next().is_some() || !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some([x, y])
}

impl WorldBoundsPolicy {
    /// Parse a [`WorldBoundsPolicy`] from the `worldspawn` block of an `.egw` / `.bsp` entity
    /// string.
    ///
    /// Returns `None` if no valid `egw_bounds_*` keys exist or if the coordinates are malformed /
    /// inverted (untrusted maps never panic).
    #[must_use]
    pub fn from_entity_string(entity_string: &str) -> Option<Self> {
        let entities = parse_entities(entity_string).ok()?;
        let worldspawn = entities.iter().find(|ent| {
            ent.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case("worldspawn"))
        })?;

        let mode_raw = worldspawn.get(WORLDSPAWN_BOUNDS_MODE_KEY)?;
        let mode = WorldBoundsEnforcementMode::parse(mode_raw)?;
        let mins_xy = parse_xy_pair(worldspawn.get(WORLDSPAWN_BOUNDS_MINS_KEY)?)?;
        let maxs_xy = parse_xy_pair(worldspawn.get(WORLDSPAWN_BOUNDS_MAXS_KEY)?)?;
        if mins_xy[0] >= maxs_xy[0] || mins_xy[1] >= maxs_xy[1] {
            return None;
        }

        let secs = worldspawn
            .get(WORLDSPAWN_BOUNDS_RETURN_SECS_KEY)
            .and_then(|raw| raw.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(DEFAULT_RETURN_TIMEOUT_SECS)
            .clamp(MIN_RETURN_TIMEOUT_SECS, MAX_RETURN_TIMEOUT_SECS);

        Some(Self {
            mode,
            mins_xy,
            maxs_xy,
            return_timeout_ms: (secs * 1000.0).round() as i32,
        })
    }

    /// Returns `true` when `origin` lies inside (or on the edge of) the playable XY rectangle.
    /// Non-finite coordinates are treated as out of bounds.
    #[inline]
    #[must_use]
    pub fn contains_xy(&self, origin: Vec3) -> bool {
        origin.x.is_finite()
            && origin.y.is_finite()
            && origin.x >= self.mins_xy[0]
            && origin.x <= self.maxs_xy[0]
            && origin.y >= self.mins_xy[1]
            && origin.y <= self.maxs_xy[1]
    }

    /// Clamp `origin` horizontally to the nearest point inside the playable XY rectangle while
    /// preserving Z elevation.
    #[inline]
    #[must_use]
    pub fn nearest_in_bounds_xy(&self, origin: Vec3) -> Vec3 {
        let x = if origin.x.is_finite() {
            origin.x.clamp(self.mins_xy[0], self.maxs_xy[0])
        } else {
            0.5 * (self.mins_xy[0] + self.maxs_xy[0])
        };
        let y = if origin.y.is_finite() {
            origin.y.clamp(self.mins_xy[1], self.maxs_xy[1])
        } else {
            0.5 * (self.mins_xy[1] + self.maxs_xy[1])
        };
        let z = if origin.z.is_finite() { origin.z } else { 0.0 };
        Vec3::new(x, y, z)
    }
}

/// Per-tick snapshot of one connected client for [`WorldBoundsTracker::tick`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundsPlayerObservation {
    /// Server client slot index (`0..max_clients`).
    pub client_num: i32,
    /// Player world-space Z-up origin.
    pub origin: Vec3,
    /// `true` when the player is alive (`health > 0` and not in limbo).
    pub alive: bool,
    /// `true` when the player is a spectator (exempt from bounds enforcement).
    pub spectator: bool,
}

/// Per-tick snapshot of one active drivable vehicle for [`WorldBoundsTracker::tick`].
#[derive(Debug, Clone, PartialEq)]
pub struct BoundsVehicleObservation {
    /// Server vehicle entity/slot identifier.
    pub vehicle_id: i32,
    /// Vehicle world-space Z-up origin.
    pub origin: Vec3,
    /// `true` when the vehicle is spawned and active (not wrecked/respawning).
    pub active: bool,
    /// Client slots currently occupying seats in this vehicle.
    pub occupant_clients: Vec<i32>,
}

/// Enforcement action emitted by [`WorldBoundsTracker::tick`] for `DedicatedServer` to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldBoundsEvent {
    /// Send a centerprint warning (`cp "..."`) to `client_num` showing `remaining_secs`.
    WarnPlayer {
        client_num: i32,
        remaining_secs: u32,
        centerprint_cmd: String,
    },
    /// Clear the out-of-bounds centerprint banner (`cp ""`) once `client_num` re-enters bounds.
    ClearPlayerWarning {
        client_num: i32,
        centerprint_cmd: String,
    },
    /// Kill `client_num` because their out-of-bounds grace period expired.
    KillPlayer {
        client_num: i32,
        reason: &'static str,
    },
    /// Eject occupants and destroy/respawn `vehicle_id` because its grace period expired.
    EjectAndDestroyVehicle {
        vehicle_id: i32,
        occupant_clients: Vec<i32>,
        reason: &'static str,
    },
}

#[derive(Debug, Clone, Copy, Default)]
struct OobCountdown {
    elapsed_ms: i32,
    last_announced_secs: Option<u32>,
}

fn format_warning_cmd(remaining_secs: u32) -> String {
    format!("cp \"^1WARNING: Leaving playable area! Return to battlefield in {remaining_secs}s\"")
}

fn remaining_whole_secs(timeout_ms: i32, elapsed_ms: i32) -> u32 {
    let rem_ms = timeout_ms.saturating_sub(elapsed_ms).max(0) as u32;
    rem_ms.div_ceil(1_000).max(1)
}

/// Stateful per-map tracker enforcing [`WorldBoundsPolicy`] out-of-bounds countdowns for players
/// and drivable vehicles.
#[derive(Debug, Clone, Default)]
pub struct WorldBoundsTracker {
    policy: Option<WorldBoundsPolicy>,
    players: BTreeMap<i32, OobCountdown>,
    vehicles: BTreeMap<i32, OobCountdown>,
    vehicle_warned_clients: BTreeSet<i32>,
}

impl WorldBoundsTracker {
    /// Create a tracker for `policy` (`None` disables enforcement).
    #[must_use]
    pub fn new(policy: Option<WorldBoundsPolicy>) -> Self {
        Self {
            policy,
            players: BTreeMap::new(),
            vehicles: BTreeMap::new(),
            vehicle_warned_clients: BTreeSet::new(),
        }
    }

    /// Convenience constructor parsing [`WorldBoundsPolicy`] directly from a map's entity string.
    #[must_use]
    pub fn from_entity_string(entity_string: &str) -> Self {
        Self::new(WorldBoundsPolicy::from_entity_string(entity_string))
    }

    /// Active policy, if any.
    #[inline]
    #[must_use]
    pub const fn policy(&self) -> Option<&WorldBoundsPolicy> {
        self.policy.as_ref()
    }

    /// Replace the active policy (e.g. on map load/restart) and clear all countdowns.
    pub fn set_policy(&mut self, policy: Option<WorldBoundsPolicy>) {
        self.policy = policy;
        self.reset();
    }

    /// Clear all active out-of-bounds countdowns.
    pub fn reset(&mut self) {
        self.players.clear();
        self.vehicles.clear();
        self.vehicle_warned_clients.clear();
    }

    /// Drop tracking state for a disconnected client slot.
    pub fn forget_player(&mut self, client_num: i32) {
        self.players.remove(&client_num);
        self.vehicle_warned_clients.remove(&client_num);
    }

    /// Drop tracking state for a removed vehicle.
    pub fn forget_vehicle(&mut self, vehicle_id: i32) {
        self.vehicles.remove(&vehicle_id);
    }

    /// Remaining grace time in milliseconds for `client_num`, or `None` if currently in bounds.
    #[must_use]
    pub fn player_remaining_ms(&self, client_num: i32) -> Option<i32> {
        let policy = self.policy?;
        let state = self.players.get(&client_num)?;
        Some(
            policy
                .return_timeout_ms
                .saturating_sub(state.elapsed_ms)
                .max(0),
        )
    }

    /// Remaining grace time in milliseconds for `vehicle_id`, or `None` if currently in bounds.
    #[must_use]
    pub fn vehicle_remaining_ms(&self, vehicle_id: i32) -> Option<i32> {
        let policy = self.policy?;
        let state = self.vehicles.get(&vehicle_id)?;
        Some(
            policy
                .return_timeout_ms
                .saturating_sub(state.elapsed_ms)
                .max(0),
        )
    }

    /// Advance out-of-bounds timers by `dt_ms` and return all warnings, banner clears, kills, and
    /// vehicle ejections to execute this server tick.
    pub fn tick(
        &mut self,
        dt_ms: i32,
        intermission: bool,
        players: &[BoundsPlayerObservation],
        vehicles: &[BoundsVehicleObservation],
    ) -> Vec<WorldBoundsEvent> {
        let Some(policy) = self.policy else {
            return Vec::new();
        };
        if !policy.mode.enforces_out_of_bounds() || dt_ms <= 0 {
            return Vec::new();
        }

        let mut events = Vec::new();
        if intermission {
            let mut to_clear: BTreeSet<i32> = self.players.keys().copied().collect();
            to_clear.extend(self.vehicle_warned_clients.iter().copied());
            self.reset();
            for client_num in to_clear {
                events.push(WorldBoundsEvent::ClearPlayerWarning {
                    client_num,
                    centerprint_cmd: "cp \"\"".to_owned(),
                });
            }
            return events;
        }

        // 1. Evaluate players (infantry and vehicle occupants).
        let mut seen_players = BTreeSet::new();
        let mut warned_this_tick = BTreeSet::new();

        for obs in players {
            seen_players.insert(obs.client_num);
            if obs.spectator || !obs.alive {
                if self.players.remove(&obs.client_num).is_some()
                    || self.vehicle_warned_clients.remove(&obs.client_num)
                {
                    events.push(WorldBoundsEvent::ClearPlayerWarning {
                        client_num: obs.client_num,
                        centerprint_cmd: "cp \"\"".to_owned(),
                    });
                }
                continue;
            }

            if policy.contains_xy(obs.origin) {
                if self.players.remove(&obs.client_num).is_some() {
                    self.vehicle_warned_clients.remove(&obs.client_num);
                    events.push(WorldBoundsEvent::ClearPlayerWarning {
                        client_num: obs.client_num,
                        centerprint_cmd: "cp \"\"".to_owned(),
                    });
                }
                continue;
            }

            let entry = self.players.entry(obs.client_num).or_default();
            entry.elapsed_ms = entry.elapsed_ms.saturating_add(dt_ms);
            if entry.elapsed_ms >= policy.return_timeout_ms {
                self.players.remove(&obs.client_num);
                self.vehicle_warned_clients.remove(&obs.client_num);
                events.push(WorldBoundsEvent::KillPlayer {
                    client_num: obs.client_num,
                    reason: "out of playable area",
                });
                continue;
            }

            let rem_secs = remaining_whole_secs(policy.return_timeout_ms, entry.elapsed_ms);
            if entry.last_announced_secs != Some(rem_secs) {
                entry.last_announced_secs = Some(rem_secs);
                warned_this_tick.insert(obs.client_num);
                events.push(WorldBoundsEvent::WarnPlayer {
                    client_num: obs.client_num,
                    remaining_secs: rem_secs,
                    centerprint_cmd: format_warning_cmd(rem_secs),
                });
            }
        }
        self.players.retain(|id, _| seen_players.contains(id));

        // 2. Evaluate drivable vehicles.
        let mut seen_vehicles = BTreeSet::new();
        for veh in vehicles {
            seen_vehicles.insert(veh.vehicle_id);
            if !veh.active || policy.contains_xy(veh.origin) {
                if self.vehicles.remove(&veh.vehicle_id).is_some() {
                    for &occ in &veh.occupant_clients {
                        if self.vehicle_warned_clients.remove(&occ)
                            && !self.players.contains_key(&occ)
                        {
                            events.push(WorldBoundsEvent::ClearPlayerWarning {
                                client_num: occ,
                                centerprint_cmd: "cp \"\"".to_owned(),
                            });
                        }
                    }
                }
                continue;
            }

            let entry = self.vehicles.entry(veh.vehicle_id).or_default();
            entry.elapsed_ms = entry.elapsed_ms.saturating_add(dt_ms);
            if entry.elapsed_ms >= policy.return_timeout_ms {
                self.vehicles.remove(&veh.vehicle_id);
                for &occ in &veh.occupant_clients {
                    self.vehicle_warned_clients.remove(&occ);
                }
                events.push(WorldBoundsEvent::EjectAndDestroyVehicle {
                    vehicle_id: veh.vehicle_id,
                    occupant_clients: veh.occupant_clients.clone(),
                    reason: "vehicle out of playable area",
                });
                continue;
            }

            let rem_secs = remaining_whole_secs(policy.return_timeout_ms, entry.elapsed_ms);
            if entry.last_announced_secs != Some(rem_secs) {
                entry.last_announced_secs = Some(rem_secs);
                for &occ in &veh.occupant_clients {
                    if !warned_this_tick.contains(&occ) && !self.players.contains_key(&occ) {
                        self.vehicle_warned_clients.insert(occ);
                        events.push(WorldBoundsEvent::WarnPlayer {
                            client_num: occ,
                            remaining_secs: rem_secs,
                            centerprint_cmd: format_warning_cmd(rem_secs),
                        });
                    }
                }
            }
        }
        self.vehicles.retain(|id, _| seen_vehicles.contains(id));

        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entity_string(mode: &str, timeout: &str) -> String {
        format!(
            "{{\n\
             \"classname\" \"worldspawn\"\n\
             \"message\" \"Open Valley\"\n\
             \"{WORLDSPAWN_BOUNDS_MODE_KEY}\" \"{mode}\"\n\
             \"{WORLDSPAWN_BOUNDS_MINS_KEY}\" \"-2048 -2048\"\n\
             \"{WORLDSPAWN_BOUNDS_MAXS_KEY}\" \"2048 2048\"\n\
             \"{WORLDSPAWN_BOUNDS_RETURN_SECS_KEY}\" \"{timeout}\"\n\
             }}\n\
             {{\n\
             \"classname\" \"team_CTF_redspawn\"\n\
             \"origin\" \"0 0 64\"\n\
             }}\n"
        )
    }

    #[test]
    fn worldspawn_policy_parses_and_rejects_malformed_bounds() {
        let ent_str = sample_entity_string("out_of_bounds", "8");
        let policy = WorldBoundsPolicy::from_entity_string(&ent_str).expect("parse policy");
        assert_eq!(policy.mode, WorldBoundsEnforcementMode::OutOfBounds);
        assert_eq!(policy.mins_xy, [-2048.0, -2048.0]);
        assert_eq!(policy.maxs_xy, [2048.0, 2048.0]);
        assert_eq!(policy.return_timeout_ms, 8_000);
        assert!(policy.contains_xy(Vec3::new(0.0, 0.0, 128.0)));
        assert!(!policy.contains_xy(Vec3::new(2049.0, 0.0, 128.0)));
        assert_eq!(
            policy.nearest_in_bounds_xy(Vec3::new(3000.0, -5000.0, 64.0)),
            Vec3::new(2048.0, -2048.0, 64.0)
        );

        // Inverted bounds are rejected safely without panicking.
        let bad = "{\n\"classname\" \"worldspawn\"\n\
                   \"egw_bounds_mode\" \"both\"\n\
                   \"egw_bounds_mins\" \"1000 0\"\n\
                   \"egw_bounds_maxs\" \"-1000 500\"\n}\n";
        assert!(WorldBoundsPolicy::from_entity_string(bad).is_none());

        // ClipWall mode parses cleanly and does not enable out-of-bounds timer enforcement.
        let clip = WorldBoundsPolicy::from_entity_string(&sample_entity_string("clip_wall", "10"))
            .expect("clip policy");
        assert!(!clip.mode.enforces_out_of_bounds());
    }

    #[test]
    fn infantry_and_vehicle_oob_warn_reset_on_reentry_and_kill_on_expiry() {
        let mut tracker =
            WorldBoundsTracker::from_entity_string(&sample_entity_string("out_of_bounds", "3"));

        // 1. Infantry leaves playable bounds -> receives immediate warning.
        let p_out = BoundsPlayerObservation {
            client_num: 1,
            origin: Vec3::new(2500.0, 0.0, 64.0),
            alive: true,
            spectator: false,
        };
        let ev1 = tracker.tick(500, false, &[p_out], &[]);
        assert!(matches!(
            ev1.as_slice(),
            [WorldBoundsEvent::WarnPlayer {
                client_num: 1,
                remaining_secs: 3,
                ..
            }]
        ));
        assert_eq!(tracker.player_remaining_ms(1), Some(2_500));

        // 2. Re-entering bounds clears timer and sends banner clear.
        let p_in = BoundsPlayerObservation {
            origin: Vec3::new(1900.0, 0.0, 64.0),
            ..p_out
        };
        let ev_back = tracker.tick(500, false, &[p_in], &[]);
        assert!(matches!(
            ev_back.as_slice(),
            [WorldBoundsEvent::ClearPlayerWarning { client_num: 1, .. }]
        ));
        assert_eq!(tracker.player_remaining_ms(1), None);

        // 3. Staying outside past full 3000ms timeout kills infantry and ejects/destroys vehicle.
        let veh_out = BoundsVehicleObservation {
            vehicle_id: 7,
            origin: Vec3::new(-2400.0, 0.0, 32.0),
            active: true,
            occupant_clients: vec![2],
        };
        let _ = tracker.tick(1_000, false, &[p_out], std::slice::from_ref(&veh_out));
        let _ = tracker.tick(1_000, false, &[p_out], std::slice::from_ref(&veh_out));
        let final_ev = tracker.tick(1_000, false, &[p_out], &[veh_out]);
        assert!(
            final_ev
                .iter()
                .any(|e| matches!(e, WorldBoundsEvent::KillPlayer { client_num: 1, .. }))
        );
        assert!(final_ev.iter().any(|e| matches!(
            e,
            WorldBoundsEvent::EjectAndDestroyVehicle {
                vehicle_id: 7,
                occupant_clients,
                ..
            } if occupant_clients == &[2]
        )));
    }

    #[test]
    fn spectators_dead_players_and_intermission_are_exempt() {
        let mut tracker =
            WorldBoundsTracker::from_entity_string(&sample_entity_string("both", "2"));

        let spec = BoundsPlayerObservation {
            client_num: 0,
            origin: Vec3::new(9000.0, 9000.0, 500.0),
            alive: true,
            spectator: true,
        };
        let dead = BoundsPlayerObservation {
            client_num: 1,
            origin: Vec3::new(9000.0, 9000.0, 500.0),
            alive: false,
            spectator: false,
        };

        for _ in 0..5 {
            let ev = tracker.tick(1_000, false, &[spec, dead], &[]);
            assert!(ev.is_empty(), "spectators and dead players must be exempt");
        }

        // Active out-of-bounds warning clears cleanly when intermission begins.
        let alive_out = BoundsPlayerObservation {
            client_num: 2,
            origin: Vec3::new(3000.0, 0.0, 64.0),
            alive: true,
            spectator: false,
        };
        let warn = tracker.tick(500, false, &[alive_out], &[]);
        assert_eq!(warn.len(), 1);
        let inter = tracker.tick(500, true, &[alive_out], &[]);
        assert!(matches!(
            inter.as_slice(),
            [WorldBoundsEvent::ClearPlayerWarning { client_num: 2, .. }]
        ));
        assert_eq!(tracker.player_remaining_ms(2), None);
    }
}
