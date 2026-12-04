//! Client-side vehicle engine loop while a scripted tank or truck mover is moving.
//!
//! Classic W:ET map scripts start the move loop late: stock-style scripts play a one-shot
//! `tank_revup` / `truck_revup` and only `playsound tank_move.wav looping` / `truck_move.wav`
//! seconds later (`UJE_goldrush` waits 3.4 s), while `followspline` already drives the hull.
//! The client fills that gap. When a tracked tank or truck mover's origin moves and the server
//! has no loop (or only its idle loop) on it, its move loop plays. The server's own move loop
//! takes over under the same `(entity, path)` key without restarting.

use std::collections::HashMap;

use glam::Vec3;

/// Stock W:ET tank sound folder (`sound/vehicles/tank/*.wav`).
const TANK_SOUND_PREFIX: &str = "sound/vehicles/tank/";
/// Stock W:ET truck sound folder (`sound/vehicles/truck/*.wav`).
const TRUCK_SOUND_PREFIX: &str = "sound/vehicles/truck/";
/// Stock move loop used until the server plays its own while a tank moves.
pub const DEFAULT_TANK_MOVE_LOOP: &str = "sound/vehicles/tank/tank_move.wav";
/// Stock move loop used until the server plays its own while a truck moves.
pub const DEFAULT_TRUCK_MOVE_LOOP: &str = "sound/vehicles/truck/truck_move.wav";
/// Per-frame origin change (Quake units) that counts as moving.
const MOVE_EPSILON: f32 = 0.05;
/// The vehicle counts as moving this long after its last origin change. This covers frames where
/// the interpolated origin holds still between snapshots.
const MOVE_HOLD_MS: i32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoverVehicleKind {
    Tank,
    Truck,
}

impl MoverVehicleKind {
    const fn default_move_loop(self) -> &'static str {
        match self {
            Self::Tank => DEFAULT_TANK_MOVE_LOOP,
            Self::Truck => DEFAULT_TRUCK_MOVE_LOOP,
        }
    }
}

#[derive(Debug, Clone)]
struct TankEngine {
    kind: MoverVehicleKind,
    origin: Vec3,
    moved_ms: Option<i32>,
    /// Last non-idle loop the server played while this vehicle moved, with its volume.
    move_loop: Option<(String, f32)>,
}

/// Scripted vehicles (`ET_MOVER`) seen this map and their motion, keyed by entity number.
#[derive(Debug, Clone, Default)]
pub struct TankEngineAudio {
    tanks: HashMap<i32, TankEngine>,
}

/// Identifies a stock tank or truck sound folder from `path`.
fn classify_vehicle_sound(path: &str) -> Option<MoverVehicleKind> {
    if path
        .get(..TANK_SOUND_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(TANK_SOUND_PREFIX))
    {
        Some(MoverVehicleKind::Tank)
    } else if path
        .get(..TRUCK_SOUND_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(TRUCK_SOUND_PREFIX))
    {
        Some(MoverVehicleKind::Truck)
    } else {
        None
    }
}

/// Whether `path` is an idle engine loop (`tank_idle.wav`, `truck_idle.wav`), which the move loop
/// replaces while moving.
fn is_idle_loop(path: &str) -> bool {
    path.to_ascii_lowercase().contains("idle")
}

impl TankEngineAudio {
    /// Forgets every tracked vehicle (map change / restart).
    pub fn clear(&mut self) {
        self.tanks.clear();
    }

    /// Tracks the `ET_MOVER` `entity_num` this frame and returns the loop to play in place of
    /// `server_loop` (`(path, volume)`), or `None` to keep the server's loop.
    ///
    /// A mover counts as a vehicle once it plays a stock tank or truck sound, or when `tank_hint`
    /// is set (a mounted-MG `script_mover` names it as its tank, `density & 4` -> `effect3Time`).
    pub fn observe(
        &mut self,
        entity_num: i32,
        tank_hint: bool,
        origin: Vec3,
        server_loop: Option<(&str, f32)>,
        time_ms: i32,
    ) -> Option<(&str, f32)> {
        if !origin.is_finite() {
            return None;
        }
        let detected_kind = server_loop
            .and_then(|(p, _)| classify_vehicle_sound(p))
            .or_else(|| tank_hint.then_some(MoverVehicleKind::Tank));
        let Some(kind) = detected_kind.or_else(|| self.tanks.get(&entity_num).map(|t| t.kind))
        else {
            return None;
        };
        let tank = self.tanks.entry(entity_num).or_insert(TankEngine {
            kind,
            origin,
            moved_ms: None,
            move_loop: None,
        });
        if let Some(new_kind) = detected_kind {
            tank.kind = new_kind;
        }
        if tank.origin.distance_squared(origin) > MOVE_EPSILON * MOVE_EPSILON {
            tank.moved_ms = Some(time_ms);
        }
        tank.origin = origin;
        let moving = tank.moved_ms.is_some_and(|t| {
            let dt = time_ms.wrapping_sub(t);
            (0..=MOVE_HOLD_MS).contains(&dt)
        });
        if !moving {
            return None;
        }
        match server_loop {
            Some((path, volume)) if !is_idle_loop(path) => {
                tank.move_loop = Some((path.to_owned(), volume));
                None
            }
            _ => Some(
                tank.move_loop
                    .as_ref()
                    .map_or((tank.kind.default_move_loop(), 1.0), |(p, v)| {
                        (p.as_str(), *v)
                    }),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: &str = "sound/vehicles/tank/tank_idle.wav";
    const MOVE: &str = "sound/vehicles/tank/tank_move.wav";
    const TRUCK_IDLE: &str = "sound/vehicles/truck/truck_idle.wav";
    const TRUCK_MOVE: &str = "sound/vehicles/truck/truck_move.wav";

    #[test]
    fn plays_move_loop_while_tank_moves_before_the_script_does() {
        let mut audio = TankEngineAudio::default();
        let at = |x: f32| Vec3::new(x, 0.0, 0.0);
        // Idle and parked: the server's idle loop stays.
        assert_eq!(audio.observe(7, false, at(0.0), Some((IDLE, 1.0)), 0), None);
        // `stopsound` + revup: no loop, tank starts rolling -> move loop.
        assert_eq!(audio.observe(7, false, at(0.0), None, 50), None);
        assert_eq!(
            audio.observe(7, false, at(2.0), None, 100),
            Some((MOVE, 1.0))
        );
        // Moving under the idle loop also swaps it for the move loop.
        assert_eq!(
            audio.observe(7, false, at(4.0), Some((IDLE, 1.0)), 150),
            Some((MOVE, 1.0))
        );
        // The script's own move loop takes over.
        assert_eq!(
            audio.observe(7, false, at(6.0), Some((MOVE, 0.8)), 200),
            None
        );
        // A gap without a loop reuses the server's move loop volume.
        assert_eq!(
            audio.observe(7, false, at(8.0), None, 250),
            Some((MOVE, 0.8))
        );
        // Stopped past the hold window: nothing.
        assert_eq!(audio.observe(7, false, at(8.0), None, 600), None);
    }

    #[test]
    fn plays_move_loop_while_classic_truck_moves_before_the_script_does() {
        let mut audio = TankEngineAudio::default();
        let at = |x: f32| Vec3::new(x, 0.0, 0.0);
        assert_eq!(
            audio.observe(9, false, at(0.0), Some((TRUCK_IDLE, 0.9)), 0),
            None
        );
        assert_eq!(audio.observe(9, false, at(0.0), None, 50), None);
        assert_eq!(
            audio.observe(9, false, at(3.0), None, 100),
            Some((TRUCK_MOVE, 1.0))
        );
        assert_eq!(
            audio.observe(9, false, at(6.0), Some((TRUCK_MOVE, 0.75)), 150),
            None
        );
        assert_eq!(
            audio.observe(9, false, at(9.0), None, 200),
            Some((TRUCK_MOVE, 0.75))
        );
    }

    #[test]
    fn mounted_mg_hint_marks_a_silent_mover_as_tank() {
        let mut audio = TankEngineAudio::default();
        assert_eq!(audio.observe(3, false, Vec3::ZERO, None, 0), None);
        assert_eq!(
            audio.observe(3, false, Vec3::X * 5.0, None, 50),
            None,
            "plain mover"
        );
        assert_eq!(audio.observe(3, true, Vec3::X * 5.0, None, 100), None);
        assert_eq!(
            audio.observe(3, true, Vec3::X * 9.0, None, 150),
            Some((MOVE, 1.0))
        );
    }
}
