//! Far-field noise cues for native clients: distant gunfire, explosions, cannon shots and
//! running vehicle engines (#171).
//!
//! The interest manager drops occluded enemies and everything past the view distance from a
//! snapshot, taking their fire events and engine state with them, so on a large `.egw` world a
//! battle is silent a few hundred units away. Every host frame this module scans what made noise
//! (player fire events, explosion temp events, vehicle guns and engines) and broadcasts a few
//! coarse [`FarNoise`] temp events (`etgold_net::far_noise`) that native clients turn into a
//! muffled, distance-delayed distant layer. Gunfire is aggregated into one cue per shooter per
//! [`GUNFIRE_WINDOW_MS`], engines refresh every [`ENGINE_REFRESH_MS`], and the number of live cues
//! is capped so the temp-entity pool and snapshot budget never starve real ordnance.
//! The interest manager keeps them away from stock-profile clients.

use std::collections::{HashMap, HashSet};

use etgold_net::far_noise::{
    FAR_NOISE_E_TYPE, FAR_NOISE_ET_EVENTS, FAR_NOISE_MAX_INTENSITY, FarNoise, FarNoiseKind,
};
use etgold_net::vehicle_defs::vehicle_def_id_to_wire_u8;
use etgold_physics::{
    EV_FIRE_WEAPON, EV_FIRE_WEAPON_AAGUN, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42,
    EV_FIRE_WEAPON_MOUNTEDMG42, EV_FIRE_WEAPONB,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::interest::EntityTeam;

/// Gunfire from one shooter is gathered into a single cue over this window.
pub(in crate::vehicles) const GUNFIRE_WINDOW_MS: i32 = 400;
/// A running engine re-announces itself this often (clients fade a far engine out after
/// missing roughly two refreshes).
pub(in crate::vehicles) const ENGINE_REFRESH_MS: i32 = 900;
/// Most cues spawned in one host frame.
const MAX_CUES_PER_FRAME: usize = 6;
/// Most far noise temp events alive at once (each holds an entity slot for its 400 ms lifetime
/// plus the 1 s reuse delay, so this bounds pool use to roughly a fifth of the slots).
const MAX_LIVE_CUES: usize = 24;
/// Speed (u/s) above which an unoccupied vehicle still counts as having its engine running.
const ENGINE_MIN_SPEED: f32 = 8.0;

/// `EV_EVENT_BITS` toggle bits on entity event numbers.
const EV_EVENT_BITS: i32 = 0x0300;
/// `EV_MISSILE_HIT` / `EV_MISSILE_MISS` / `EV_MISSILE_MISS_LARGE` / `EV_MORTAR_IMPACT`.
const EXPLOSION_EVENTS: [i32; 4] = [58, 59, 88, 89];
/// `EV_MISSILE_MISS_LARGE`: an airstrike / very big explosion.
const EV_MISSILE_MISS_LARGE: i32 = 88;

/// Mounted MG42 (`WP_MOBILE_MG42`) and Browning (`WP_MOBILE_BROWNING`) weapon numbers used for
/// vehicle top guns and emplacements.
const WP_MOBILE_MG42: i32 = 30;
const WP_MOBILE_BROWNING: i32 = 49;

/// Weapons whose shots carry far: pistols, SMGs (not the silenced Sten), rifles and MGs.
/// Knives, silenced weapons, tools, thrown items and rocket launches (their impact is what
/// carries) stay quiet.
const LOUD_FIREARMS: [i32; 19] = [
    2, 3, 7, 8, 23, 24, 25, 30, 31, 32, 35, 36, 40, 41, 42, 47, 49, 50, 54,
];

/// Explosive weapons whose impacts carry far (grenades, rockets, mortars, artillery, dynamite,
/// mines, satchels, rifle grenades, airstrikes).
const EXPLOSIVES: [i32; 17] = [
    4, 5, 9, 13, 15, 17, 18, 26, 27, 34, 37, 38, 43, 51, 52, 53, 55,
];

#[must_use]
pub(in crate::vehicles) fn is_loud_firearm(weapon: i32) -> bool {
    LOUD_FIREARMS.contains(&weapon)
}

#[must_use]
pub(in crate::vehicles) fn is_explosive(weapon: i32) -> bool {
    EXPLOSIVES.contains(&weapon)
}

/// Explosives heard further than a grenade (intensity `1` on the wire).
const fn is_large_explosive(weapon: i32) -> bool {
    matches!(weapon, 13 | 15 | 17 | 18 | 27 | 55)
}

/// Gunfire burst being gathered for one source entity.
#[derive(Debug, Clone, Copy)]
struct Burst {
    window_start_ms: i32,
    shots: u8,
    origin: Vec3,
    weapon: i32,
}

/// Far noise bookkeeping carried across host frames.
#[derive(Debug, Default)]
pub(in crate::vehicles) struct FarNoiseState {
    /// Last scanned `es_event_sequence` per client.
    player_seq: HashMap<i32, i32>,
    /// Open gunfire bursts per source entity.
    bursts: HashMap<i32, Burst>,
    /// Temp events already scanned, as `(entity number, expire time)`.
    seen_temp: HashSet<(i32, i32)>,
    seen_scratch: HashSet<(i32, i32)>,
    /// Next engine refresh time per vehicle entity.
    engine_next_ms: HashMap<i32, i32>,
    /// Reusable set of active vehicle entity numbers for engine retention.
    running_scratch: HashSet<i32>,
    /// Cues to spawn this frame, most important first.
    pending: Vec<FarNoise>,
}

impl FarNoiseState {
    /// A shot from `source` at `now`. The first shot of a burst is announced at once (so a single
    /// rifle shot is not delayed); later ones are counted into the next window's cue.
    fn note_shot(&mut self, source: i32, origin: Vec3, weapon: i32, now: i32) {
        if !origin.is_finite() {
            return;
        }
        match self.bursts.get_mut(&source) {
            Some(burst) => {
                burst.shots = burst.shots.saturating_add(1).min(FAR_NOISE_MAX_INTENSITY);
                burst.origin = origin;
                burst.weapon = weapon;
            }
            None => {
                self.bursts.insert(
                    source,
                    Burst {
                        window_start_ms: now,
                        shots: 0,
                        origin,
                        weapon,
                    },
                );
                self.pending.push(gunfire_cue(source, origin, weapon, 1));
            }
        }
    }

    /// Close every burst window that ended by `now`: emit what was gathered, or forget a quiet
    /// shooter.
    fn flush_bursts(&mut self, now: i32) {
        let pending = &mut self.pending;
        self.bursts.retain(|&source, burst| {
            if now.saturating_sub(burst.window_start_ms) < GUNFIRE_WINDOW_MS {
                return true;
            }
            if burst.shots == 0 {
                return false;
            }
            pending.push(gunfire_cue(source, burst.origin, burst.weapon, burst.shots));
            burst.shots = 0;
            burst.window_start_ms = now;
            true
        });
    }

    /// New fire events in a client's entity event ring since the last scan, returned inline
    /// without heap allocation.
    fn scan_player_events(
        &mut self,
        client_num: i32,
        sequence: i32,
        events: &[i32],
    ) -> ([i32; 4], usize) {
        let prev = self.player_seq.insert(client_num, sequence);
        // A client seen for the first time starts from its current sequence (like
        // `CG_ResetEntity`): its old ring entries are not replayed.
        let prev = prev.unwrap_or(sequence);
        let count = (sequence - prev)
            .rem_euclid(256)
            .min(events.len() as i32)
            .min(4);
        let len = events.len().max(1);
        let mut out = [0i32; 4];
        let mut n = 0usize;
        for back in 0..count {
            let slot = ((sequence - 1 - back).rem_euclid(256) as usize) % len;
            if let Some(&raw) = events.get(slot) {
                let ev = raw & !EV_EVENT_BITS;
                if is_fire_event(ev) {
                    out[n] = ev;
                    n += 1;
                }
            }
        }
        (out, n)
    }
}

const fn is_fire_event(ev: i32) -> bool {
    matches!(
        ev,
        EV_FIRE_WEAPON
            | EV_FIRE_WEAPONB
            | EV_FIRE_WEAPON_LASTSHOT
            | EV_FIRE_WEAPON_MG42
            | EV_FIRE_WEAPON_MOUNTEDMG42
            | EV_FIRE_WEAPON_AAGUN
    )
}

fn gunfire_cue(source: i32, origin: Vec3, weapon: i32, shots: u8) -> FarNoise {
    FarNoise {
        kind: FarNoiseKind::Gunfire,
        origin,
        intensity: shots.clamp(1, FAR_NOISE_MAX_INTENSITY),
        source: Some(source),
        weapon,
        vehicle_def_wire_id: 0,
    }
}

/// Engine load nibble (`0` idle .. `15` flat out) from hull speed.
fn engine_load(speed: f32, max_speed: f32) -> u8 {
    let max = if max_speed.is_finite() && max_speed > 1.0 {
        max_speed
    } else {
        400.0
    };
    let frac = if speed.is_finite() {
        (speed / max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (frac * f32::from(FAR_NOISE_MAX_INTENSITY)).round() as u8
}

/// Wire priority of a pending cue (explosions and cannon first, engines last).
const fn cue_rank(kind: FarNoiseKind) -> u8 {
    match kind {
        FarNoiseKind::Explosion | FarNoiseKind::Cannon => 0,
        FarNoiseKind::Gunfire => 1,
        FarNoiseKind::Engine => 2,
    }
}

impl NativeVehicleGameHost {
    /// End of `run_frame`: gather this frame's noise and broadcast far noise cues.
    pub(in crate::vehicles) fn far_noise_frame(&mut self, level_time: i32) {
        let mut state = std::mem::take(&mut self.far_noise);
        state.pending.clear();

        // 1. Player gunfire from each client's mirrored entity event ring.
        state
            .player_seq
            .retain(|cn, _| self.players.get(cn).is_some_and(|p| !p.spectator));
        for (&client_num, player) in &self.players {
            if player.spectator {
                continue;
            }
            let (fired, count) =
                state.scan_player_events(client_num, player.es_event_sequence, &player.es_events);
            for &ev in &fired[..count] {
                let weapon = if matches!(ev, EV_FIRE_WEAPON_MG42 | EV_FIRE_WEAPON_MOUNTEDMG42) {
                    WP_MOBILE_MG42
                } else {
                    player.pm_ps.weapon
                };
                if ev == EV_FIRE_WEAPON_AAGUN || is_loud_firearm(weapon) {
                    state.note_shot(client_num, player.wire_ps.origin, weapon, level_time);
                }
            }
        }

        // 2. Explosions among this frame's new temp events.
        state.seen_scratch.clear();
        for temp in &self.ordnance.temp_events {
            let key = (temp.state.number, temp.expire_at_ms);
            state.seen_scratch.insert(key);
            if state.seen_temp.contains(&key) || temp.state.e_type == FAR_NOISE_E_TYPE {
                continue;
            }
            let ev = temp.state.e_type - FAR_NOISE_ET_EVENTS;
            if !EXPLOSION_EVENTS.contains(&ev) {
                continue;
            }
            let weapon = temp.state.weapon;
            let large = ev == EV_MISSILE_MISS_LARGE || is_large_explosive(weapon);
            if !(large || is_explosive(weapon)) {
                continue;
            }
            let origin = if temp.state.pos.tr_base.is_finite() {
                temp.state.pos.tr_base
            } else {
                temp.state.origin
            };
            if origin.is_finite() {
                state.pending.push(FarNoise {
                    kind: FarNoiseKind::Explosion,
                    origin,
                    intensity: u8::from(large),
                    source: None,
                    weapon,
                    vehicle_def_wire_id: 0,
                });
            }
        }
        std::mem::swap(&mut state.seen_temp, &mut state.seen_scratch);

        // 3. Vehicle guns and engines.
        state.running_scratch.clear();
        for vehicle in self.vehicles.iter().filter(|v| v.is_present()) {
            if vehicle.is_destroyed() {
                continue;
            }
            let origin = vehicle.move_state.origin;
            let ent = vehicle.entity_num;
            if vehicle.cannon_fired_this_tick {
                state.pending.push(FarNoise {
                    kind: FarNoiseKind::Cannon,
                    origin,
                    intensity: 1,
                    source: Some(ent),
                    weapon: 0,
                    vehicle_def_wire_id: 0,
                });
            }
            if vehicle.mg_fired_this_tick {
                let weapon = if vehicle.team == EntityTeam::Allies {
                    WP_MOBILE_BROWNING
                } else {
                    WP_MOBILE_MG42
                };
                state.note_shot(ent, origin, weapon, level_time);
            }
            let speed = vehicle.move_state.velocity.length();
            if vehicle.has_any_occupant() || speed > ENGINE_MIN_SPEED {
                state.running_scratch.insert(ent);
                let due = state
                    .engine_next_ms
                    .get(&ent)
                    .is_none_or(|&next| level_time >= next);
                if due {
                    state.pending.push(FarNoise {
                        kind: FarNoiseKind::Engine,
                        origin,
                        intensity: engine_load(speed, vehicle.spec.max_forward_speed),
                        source: Some(ent),
                        weapon: 0,
                        vehicle_def_wire_id: vehicle_def_id_to_wire_u8(vehicle.def_id.0)
                            .unwrap_or(0),
                    });
                }
            }
        }
        state
            .engine_next_ms
            .retain(|ent, _| state.running_scratch.contains(ent));

        state.flush_bursts(level_time);

        // 4. Spawn the most important cues within the frame and live-cue budgets.
        let live = self
            .ordnance
            .temp_events
            .iter()
            .filter(|t| t.state.e_type == FAR_NOISE_E_TYPE)
            .count();
        let budget = MAX_CUES_PER_FRAME.min(MAX_LIVE_CUES.saturating_sub(live));
        state.pending.sort_by_key(|cue| cue_rank(cue.kind));
        for cue in state.pending.iter().take(budget) {
            if self
                .ordnance
                .spawn_broadcast_event(cue.to_entity_state(0), level_time)
                .is_none()
            {
                break;
            }
            if cue.kind == FarNoiseKind::Engine
                && let Some(ent) = cue.source
            {
                state
                    .engine_next_ms
                    .insert(ent, level_time.saturating_add(ENGINE_REFRESH_MS));
            }
        }
        state.pending.clear();
        self.far_noise = state;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_shot_is_immediate_and_a_burst_is_aggregated_per_window() {
        let mut s = FarNoiseState::default();
        let pos = Vec3::new(100.0, 200.0, 0.0);
        s.note_shot(3, pos, 3, 1_000);
        assert_eq!(s.pending.len(), 1);
        assert_eq!(s.pending[0].intensity, 1);
        s.pending.clear();
        for t in [1_080, 1_160, 1_240, 1_320] {
            s.note_shot(3, pos, 3, t);
        }
        s.flush_bursts(1_350);
        assert!(s.pending.is_empty(), "window still open");
        s.flush_bursts(1_400);
        assert_eq!(s.pending.len(), 1);
        assert_eq!(s.pending[0].intensity, 4);
        assert_eq!(s.pending[0].source, Some(3));
        s.pending.clear();
        // A quiet window closes the burst; the next shot is announced at once again.
        s.flush_bursts(1_800);
        assert!(s.pending.is_empty());
        s.note_shot(3, pos, 3, 1_900);
        assert_eq!(s.pending.len(), 1);
    }

    #[test]
    fn player_ring_scan_skips_history_and_finds_new_fire_events() {
        let mut s = FarNoiseState::default();
        let mut ring = [EV_FIRE_WEAPON; 4];
        // First sight: nothing replayed.
        assert_eq!(s.scan_player_events(0, 10, &ring).1, 0);
        ring[2] = EV_FIRE_WEAPON | 0x100;
        ring[3] = 34; // EV_FILL_CLIP
        // Two new events (slots 2 and 3): one shot, one reload.
        let (fired, n) = s.scan_player_events(0, 12, &ring);
        assert_eq!(&fired[..n], &[EV_FIRE_WEAPON]);
        // Sequence wraps at 256.
        s.player_seq.insert(1, 255);
        assert_eq!(s.scan_player_events(1, 1, &[EV_FIRE_WEAPON_MG42; 4]).1, 2);
    }

    #[test]
    fn weapon_classes_and_engine_load() {
        assert!(is_loud_firearm(8) && is_loud_firearm(30) && !is_loud_firearm(10));
        assert!(!is_loud_firearm(1) && !is_loud_firearm(14));
        assert!(is_explosive(4) && is_explosive(55) && !is_explosive(1));
        assert!(is_large_explosive(15) && !is_large_explosive(4));
        assert_eq!(engine_load(0.0, 400.0), 0);
        assert_eq!(engine_load(400.0, 400.0), 15);
        assert_eq!(engine_load(f32::NAN, 0.0), 0);
        assert!(cue_rank(FarNoiseKind::Explosion) < cue_rank(FarNoiseKind::Engine));
    }
}
