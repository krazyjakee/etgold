//! Vehicle audio path classification, canonical stock paths, and archetype descriptors.

use etgold_physics::VehicleType;

use crate::audio::cache::normalize_sound_path_cow;

// Original W:ET (`pak0.pk3`) vehicle audio paths.
pub const SOUND_TANK_IDLE: &str = "sound/vehicles/tank/tank_idle.wav";
pub const SOUND_TANK_MOVE: &str = "sound/vehicles/tank/tank_move.wav";
pub const SOUND_TANK_REVUP: &str = "sound/vehicles/tank/tank_revup.wav";
pub const SOUND_TANK_REVDOWN: &str = "sound/vehicles/tank/tank_revdown.wav";
pub const SOUND_TANK_TURRET_START: &str = "sound/vehicles/tank/turret_end.wav";
pub const SOUND_TANK_TURRET_SPIN: &str = "sound/vehicles/tank/turret_spin.wav";
pub const SOUND_TANK_TURRET_STOP: &str = "sound/vehicles/tank/turret_end.wav";

pub const SOUND_TRUCK_IDLE: &str = "sound/vehicles/truck/truck_idle.wav";
pub const SOUND_TRUCK_MOVE: &str = "sound/vehicles/truck/truck_move.wav";
pub const SOUND_TRUCK_REVUP: &str = "sound/vehicles/truck/truck_revup.wav";
pub const SOUND_TRUCK_REVDOWN: &str = "sound/vehicles/truck/truck_revdown.wav";

/// Stock landing sound pitched down for heavy damped chassis/suspension impacts.
pub const SOUND_VEHICLE_SUSPENSION_THUMP: &str = "sound/player/land1.wav";

/// Audible range (Quake units) for Native drivable vehicle engines.
pub const NATIVE_VEHICLE_ENGINE_RANGE: f32 = 1_850.0;
/// Audible range (Quake units) for tank turret traverse cues.
pub const TURRET_AUDIO_RANGE: f32 = 1_050.0;
/// Audible range (Quake units) for suspension landing thumps.
pub const SUSPENSION_THUMP_RANGE: f32 = 900.0;

/// High-level vehicle audio profile shared by Native `ET_VEHICLE` and classic W:ET `ET_MOVER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VehicleAudioArchetype {
    Tank,
    Truck,
    Generic,
}

/// Resolved idle / move loop pair and archetype for a vehicle engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleLoopSpec {
    pub archetype: VehicleAudioArchetype,
    pub idle_path: String,
    pub move_path: Option<String>,
    pub revup_path: Option<&'static str>,
    pub revdown_path: Option<&'static str>,
    /// `true` when the incoming classic loop path explicitly named a move/drive loop.
    pub is_move_hint: bool,
}

impl VehicleLoopSpec {
    /// Canonical loop spec for a Native drivable vehicle archetype.
    #[must_use]
    pub fn for_native(vtype: VehicleType) -> Self {
        match vtype {
            VehicleType::Tank => Self {
                archetype: VehicleAudioArchetype::Tank,
                idle_path: SOUND_TANK_IDLE.to_owned(),
                move_path: Some(SOUND_TANK_MOVE.to_owned()),
                revup_path: Some(SOUND_TANK_REVUP),
                revdown_path: Some(SOUND_TANK_REVDOWN),
                is_move_hint: false,
            },
            VehicleType::TransportTruck => Self {
                archetype: VehicleAudioArchetype::Truck,
                idle_path: SOUND_TRUCK_IDLE.to_owned(),
                move_path: Some(SOUND_TRUCK_MOVE.to_owned()),
                revup_path: Some(SOUND_TRUCK_REVUP),
                revdown_path: Some(SOUND_TRUCK_REVDOWN),
                is_move_hint: false,
            },
        }
    }
}

/// One-shot rev transition cue emitted by classic map scripts (`EV_GENERAL_SOUND`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleRevCue {
    RevUp,
    RevDown,
}

/// Filename tokens under `sound/vehicles/` that identify non-engine cues (weapons, turrets,
/// one-shot transitions, impacts, doors, alarms) which must stay on normal playback.
const NON_ENGINE_TOKENS: &[&str] = &[
    "fire", "turret", "revup", "revdown", "rev_up", "rev_down", "strike", "expl", "horn", "siren",
    "brake", "skid", "hit", "damage", "repair", "open", "close", "door", "die", "death", "start",
    "stop", "20mm", "mg42", "browning", "shell", "reload", "beep", "alarm", "gun", "cannon",
];

fn split_dir_file(normalized: &str) -> (&str, &str) {
    match normalized.rfind('/') {
        Some(idx) => (&normalized[..=idx], &normalized[idx + 1..]),
        None => ("", normalized),
    }
}

/// Replaces the first occurrence of `from` in `file` with `to` to derive a companion idle/move
/// loop filename (e.g. `tiger_idle.wav` <-> `tiger_move.wav`).
fn swap_token(dir: &str, file: &str, from: &str, to: &str) -> Option<String> {
    let pos = file.find(from)?;
    let mut out = String::with_capacity(dir.len() + file.len() + to.len());
    out.push_str(dir);
    out.push_str(&file[..pos]);
    out.push_str(to);
    out.push_str(&file[pos + from.len()..]);
    Some(out)
}

/// Classifies a classic W:ET looping sound path as a vehicle engine loop, returning its
/// archetype and paired idle/move paths when it lives under `sound/vehicles/`.
#[must_use]
pub fn classify_vehicle_engine_loop(path: &str) -> Option<VehicleLoopSpec> {
    let p = normalize_sound_path_cow(path);
    if !p.starts_with("sound/vehicles/") {
        return None;
    }
    let (dir, file) = split_dir_file(&p);
    if file.is_empty() || NON_ENGINE_TOKENS.iter().any(|tok| file.contains(tok)) {
        return None;
    }

    let (archetype, revup_path, revdown_path) = if p.starts_with("sound/vehicles/tank/") {
        (
            VehicleAudioArchetype::Tank,
            Some(SOUND_TANK_REVUP),
            Some(SOUND_TANK_REVDOWN),
        )
    } else if p.starts_with("sound/vehicles/truck/") {
        (
            VehicleAudioArchetype::Truck,
            Some(SOUND_TRUCK_REVUP),
            Some(SOUND_TRUCK_REVDOWN),
        )
    } else {
        (VehicleAudioArchetype::Generic, None, None)
    };

    if file.contains("idle") {
        let move_path = swap_token(dir, file, "idle", "move");
        Some(VehicleLoopSpec {
            archetype,
            idle_path: p.into_owned(),
            move_path,
            revup_path,
            revdown_path,
            is_move_hint: false,
        })
    } else if file.contains("move") {
        let idle_path = swap_token(dir, file, "move", "idle").unwrap_or_else(|| p.to_string());
        let move_path = if idle_path == p.as_ref() {
            None
        } else {
            Some(p.into_owned())
        };
        Some(VehicleLoopSpec {
            archetype,
            idle_path,
            move_path,
            revup_path,
            revdown_path,
            is_move_hint: true,
        })
    } else {
        // Single-file custom/stock vehicle loop (e.g. `sound/vehicles/tug/tug_loop.wav`).
        Some(VehicleLoopSpec {
            archetype,
            idle_path: p.into_owned(),
            move_path: None,
            revup_path,
            revdown_path,
            is_move_hint: false,
        })
    }
}

/// Returns `true` when `path` is a vehicle engine loop handled by `VehicleEngineAudio`.
#[must_use]
pub fn is_vehicle_engine_loop_path(path: &str) -> bool {
    classify_vehicle_engine_loop(path).is_some()
}

/// Identifies a classic map script `revup` or `revdown` one-shot under `sound/vehicles/`.
#[must_use]
pub fn classify_vehicle_rev_cue(path: &str) -> Option<VehicleRevCue> {
    let p = normalize_sound_path_cow(path);
    if !p.starts_with("sound/vehicles/") {
        return None;
    }
    let (_, file) = split_dir_file(&p);
    if file.contains("revup") || file.contains("rev_up") {
        Some(VehicleRevCue::RevUp)
    } else if file.contains("revdown") || file.contains("rev_down") {
        Some(VehicleRevCue::RevDown)
    } else {
        None
    }
}
