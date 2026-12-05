//! Vehicle audio path classification, canonical stock paths, and archetype descriptors.

use etgold_physics::{DynamicVehicleSpec, VehicleAudioProfile, VehicleDefinition, VehicleType};

use crate::audio::cache::normalize_sound_path_cow;

// Original W:ET (`pak0.pk3`) vehicle audio paths.
pub const SOUND_TANK_IDLE: &str = "sound/vehicles/tank/tank_idle.wav";
pub const SOUND_TANK_MOVE: &str = "sound/vehicles/tank/tank_move.wav";
pub const SOUND_TANK_REVUP: &str = "sound/vehicles/tank/tank_revup.wav";
pub const SOUND_TANK_REVDOWN: &str = "sound/vehicles/tank/tank_revdown.wav";
pub const SOUND_TANK_START: &str = "sound/vehicles/tank/tank_start.wav";
pub const SOUND_TANK_STOP: &str = "sound/vehicles/tank/tank_stop.wav";
pub const SOUND_TANK_TURRET_START: &str = "sound/vehicles/tank/turret_end.wav";
pub const SOUND_TANK_TURRET_SPIN: &str = "sound/vehicles/tank/turret_spin.wav";
pub const SOUND_TANK_TURRET_STOP: &str = "sound/vehicles/tank/turret_end.wav";

pub const SOUND_TRUCK_IDLE: &str = "sound/vehicles/truck/truck_idle.wav";
pub const SOUND_TRUCK_MOVE: &str = "sound/vehicles/truck/truck_move.wav";
pub const SOUND_TRUCK_REVUP: &str = "sound/vehicles/truck/truck_revup.wav";
pub const SOUND_TRUCK_REVDOWN: &str = "sound/vehicles/truck/truck_revdown.wav";
pub const SOUND_TRUCK_START: &str = "sound/vehicles/truck/truck_start.wav";
pub const SOUND_TRUCK_STOP: &str = "sound/vehicles/truck/truck_stop.wav";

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

impl VehicleAudioArchetype {
    #[must_use]
    pub const fn from_audio_profile(profile: VehicleAudioProfile) -> Self {
        match profile {
            VehicleAudioProfile::Tank => Self::Tank,
            VehicleAudioProfile::Truck => Self::Truck,
            VehicleAudioProfile::Generic => Self::Generic,
        }
    }
}

/// Resolved idle / move / track-or-tyre loop set and mechanical cues for a vehicle engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleLoopSpec {
    pub archetype: VehicleAudioArchetype,
    pub idle_path: String,
    pub move_path: Option<String>,
    pub revup_path: Option<String>,
    pub revdown_path: Option<String>,
    /// Engine cold-start one-shot (stock `*_start.wav`); falls back to `revup_path` when `None`.
    pub start_path: Option<String>,
    /// Engine shutdown one-shot (stock `*_stop.wav`); falls back to `revdown_path` when `None`.
    pub stop_path: Option<String>,
    /// Optional continuous track clatter or tyre roll loop layer (`[audio] track_or_tyre_loop`).
    pub track_or_tyre_path: Option<String>,
    /// Optional turret traverse spin loop (`[audio] turret_spin` / `turret_loop`).
    pub turret_spin_path: Option<String>,
    /// Optional turret traverse stop cue (`[audio] turret_stop`).
    pub turret_stop_path: Option<String>,
    /// Optional suspension landing impact cue (`[audio] suspension_thump`).
    pub suspension_thump_path: Option<String>,
    /// Optional custom horn sound override (`[audio] horn`).
    pub horn_path: Option<String>,
    /// Optional custom weapon firing sound override (`[audio] weapon_fire` / weapon `fire_sound`).
    pub weapon_fire_path: Option<String>,
    /// `true` when the incoming classic loop path explicitly named a move/drive loop.
    pub is_move_hint: bool,
}

impl VehicleLoopSpec {
    /// Built-in idle loop fallback for this vehicle's archetype when a custom VFS path is missing.
    #[must_use]
    pub const fn fallback_idle_path(&self) -> &'static str {
        match self.archetype {
            VehicleAudioArchetype::Tank => SOUND_TANK_IDLE,
            VehicleAudioArchetype::Truck | VehicleAudioArchetype::Generic => SOUND_TRUCK_IDLE,
        }
    }

    /// Built-in move loop fallback for this vehicle's archetype when a custom VFS path is missing.
    #[must_use]
    pub const fn fallback_move_path(&self) -> &'static str {
        match self.archetype {
            VehicleAudioArchetype::Tank => SOUND_TANK_MOVE,
            VehicleAudioArchetype::Truck | VehicleAudioArchetype::Generic => SOUND_TRUCK_MOVE,
        }
    }

    /// Built-in rev-up cue fallback for this vehicle's archetype.
    #[must_use]
    pub const fn fallback_revup_path(&self) -> &'static str {
        match self.archetype {
            VehicleAudioArchetype::Tank => SOUND_TANK_REVUP,
            VehicleAudioArchetype::Truck | VehicleAudioArchetype::Generic => SOUND_TRUCK_REVUP,
        }
    }

    /// Built-in rev-down cue fallback for this vehicle's archetype.
    #[must_use]
    pub const fn fallback_revdown_path(&self) -> &'static str {
        match self.archetype {
            VehicleAudioArchetype::Tank => SOUND_TANK_REVDOWN,
            VehicleAudioArchetype::Truck | VehicleAudioArchetype::Generic => SOUND_TRUCK_REVDOWN,
        }
    }

    /// Canonical loop spec for a built-in Native drivable vehicle archetype.
    #[must_use]
    pub fn for_native(vtype: VehicleType) -> Self {
        match vtype {
            VehicleType::Tank => Self {
                archetype: VehicleAudioArchetype::Tank,
                idle_path: SOUND_TANK_IDLE.to_owned(),
                move_path: Some(SOUND_TANK_MOVE.to_owned()),
                revup_path: Some(SOUND_TANK_REVUP.to_owned()),
                revdown_path: Some(SOUND_TANK_REVDOWN.to_owned()),
                start_path: Some(SOUND_TANK_START.to_owned()),
                stop_path: Some(SOUND_TANK_STOP.to_owned()),
                track_or_tyre_path: None,
                turret_spin_path: Some(SOUND_TANK_TURRET_SPIN.to_owned()),
                turret_stop_path: Some(SOUND_TANK_TURRET_STOP.to_owned()),
                suspension_thump_path: Some(SOUND_VEHICLE_SUSPENSION_THUMP.to_owned()),
                horn_path: None,
                weapon_fire_path: None,
                is_move_hint: false,
            },
            VehicleType::TransportTruck => Self {
                archetype: VehicleAudioArchetype::Truck,
                idle_path: SOUND_TRUCK_IDLE.to_owned(),
                move_path: Some(SOUND_TRUCK_MOVE.to_owned()),
                revup_path: Some(SOUND_TRUCK_REVUP.to_owned()),
                revdown_path: Some(SOUND_TRUCK_REVDOWN.to_owned()),
                start_path: Some(SOUND_TRUCK_START.to_owned()),
                stop_path: Some(SOUND_TRUCK_STOP.to_owned()),
                track_or_tyre_path: None,
                turret_spin_path: None,
                turret_stop_path: None,
                suspension_thump_path: Some(SOUND_VEHICLE_SUSPENSION_THUMP.to_owned()),
                horn_path: None,
                weapon_fire_path: None,
                is_move_hint: false,
            },
        }
    }

    /// Resolve looping and mechanical sound layers from any data-driven [`VehicleDefinition`] +
    /// [`DynamicVehicleSpec`], falling back cleanly to tracked/wheeled defaults when `[audio]`
    /// paths are omitted.
    #[must_use]
    pub fn for_definition(def: &VehicleDefinition, spec: &DynamicVehicleSpec) -> Self {
        let profile = def.effective_audio_profile();
        let archetype = VehicleAudioArchetype::from_audio_profile(profile);
        let use_tank_defaults = match profile {
            VehicleAudioProfile::Tank => true,
            VehicleAudioProfile::Truck => false,
            VehicleAudioProfile::Generic => spec.tracked,
        };
        let (default_idle, default_move, default_revup, default_revdown) = if use_tank_defaults {
            (
                SOUND_TANK_IDLE,
                SOUND_TANK_MOVE,
                SOUND_TANK_REVUP,
                SOUND_TANK_REVDOWN,
            )
        } else {
            (
                SOUND_TRUCK_IDLE,
                SOUND_TRUCK_MOVE,
                SOUND_TRUCK_REVUP,
                SOUND_TRUCK_REVDOWN,
            )
        };

        let custom_idle = def.audio.idle_loop.is_some();
        let idle_path = def
            .audio
            .idle_loop
            .clone()
            .unwrap_or_else(|| default_idle.to_owned());
        let move_path = def
            .audio
            .move_loop
            .clone()
            .or_else(|| (!custom_idle).then(|| default_move.to_owned()));
        let revup_path = def
            .audio
            .rev_up
            .clone()
            .or_else(|| (!custom_idle).then(|| default_revup.to_owned()));
        let revdown_path = def
            .audio
            .rev_down
            .clone()
            .or_else(|| (!custom_idle).then(|| default_revdown.to_owned()));
        // Stock `*_start` / `*_stop` cues accompany the stock engine loops they were recorded
        // with; custom engine loops fall back to their own `rev_up` / `rev_down`.
        let (start_path, stop_path) = stock_start_stop_paths(&idle_path);
        let has_turret = spec.turret_slew_deg_per_sec > 0.0;
        let turret_spin_path = def
            .audio
            .turret_spin
            .clone()
            .or_else(|| has_turret.then(|| SOUND_TANK_TURRET_SPIN.to_owned()));
        let turret_stop_path = def
            .audio
            .turret_stop
            .clone()
            .or_else(|| has_turret.then(|| SOUND_TANK_TURRET_STOP.to_owned()));
        let suspension_thump_path = def
            .audio
            .suspension_thump
            .clone()
            .or_else(|| Some(SOUND_VEHICLE_SUSPENSION_THUMP.to_owned()));
        let weapon_fire_path = def
            .weapons
            .main_cannon
            .as_ref()
            .and_then(|c| c.fire_sound.clone())
            .or_else(|| {
                def.weapons
                    .custom
                    .iter()
                    .find_map(|w| w.fire_sound.clone())
            })
            .or_else(|| def.audio.effective_main_weapon_fire().map(str::to_owned))
            .or_else(|| def.audio.effective_mg_fire().map(str::to_owned));

        Self {
            archetype,
            idle_path,
            move_path,
            revup_path,
            revdown_path,
            start_path,
            stop_path,
            track_or_tyre_path: def.audio.track_or_tyre_loop.clone(),
            turret_spin_path,
            turret_stop_path,
            suspension_thump_path,
            horn_path: def.audio.horn.clone(),
            weapon_fire_path,
            is_move_hint: false,
        }
    }
}

/// Stock W:ET engine start-up / shutdown one-shots matching the stock engine loop folder of
/// `idle_path` (`sound/vehicles/tank/` or `sound/vehicles/truck/`), else `(None, None)`.
fn stock_start_stop_paths(idle_path: &str) -> (Option<String>, Option<String>) {
    let p = normalize_sound_path_cow(idle_path);
    if p.starts_with("sound/vehicles/tank/") {
        (
            Some(SOUND_TANK_START.to_owned()),
            Some(SOUND_TANK_STOP.to_owned()),
        )
    } else if p.starts_with("sound/vehicles/truck/") {
        (
            Some(SOUND_TRUCK_START.to_owned()),
            Some(SOUND_TRUCK_STOP.to_owned()),
        )
    } else {
        (None, None)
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
            Some(SOUND_TANK_REVUP.to_owned()),
            Some(SOUND_TANK_REVDOWN.to_owned()),
        )
    } else if p.starts_with("sound/vehicles/truck/") {
        (
            VehicleAudioArchetype::Truck,
            Some(SOUND_TRUCK_REVUP.to_owned()),
            Some(SOUND_TRUCK_REVDOWN.to_owned()),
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
            start_path: None,
            stop_path: None,
            track_or_tyre_path: None,
            turret_spin_path: None,
            turret_stop_path: None,
            suspension_thump_path: None,
            horn_path: None,
            weapon_fire_path: None,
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
            start_path: None,
            stop_path: None,
            track_or_tyre_path: None,
            turret_spin_path: None,
            turret_stop_path: None,
            suspension_thump_path: None,
            horn_path: None,
            weapon_fire_path: None,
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
            start_path: None,
            stop_path: None,
            track_or_tyre_path: None,
            turret_spin_path: None,
            turret_stop_path: None,
            suspension_thump_path: None,
            horn_path: None,
            weapon_fire_path: None,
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
