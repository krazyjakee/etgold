//! Pure-Rust vehicle engine audio synthesis parameters: path classification for classic W:ET
//! scripted vehicles, virtual RPM / throttle-load / 4-speed gearbox model, equal-power idle-to-move
//! crossfade, organic idle lope, Doppler pitch, dynamic lowpass cutoff, tank turret traverse, and
//! suspension landing thump detection.

use std::f32::consts::{FRAC_PI_2, TAU};

use etgold_physics::{
    DynamicVehicleSpec, TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleAudioProfile, VehicleDefinition,
    VehicleType,
};

use crate::audio::cache::normalize_sound_path_cow;
use crate::audio::channels::NO_MUFFLE_CUTOFF_HZ;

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

/// Speed of sound in Quake units/sec (`343 m/s * 32 u/m ≈ 11,000 u/s`).
const SPEED_OF_SOUND_QU: f32 = 11_000.0;
/// Maximum Doppler pitch deviation (`±4.5%`) to keep shifts subtle and artifact-free.
const DOPPLER_MIN: f32 = 0.955;
const DOPPLER_MAX: f32 = 1.045;

/// Engine fade-in time constant (seconds) on cold start.
const ENVELOPE_FADE_IN_SECS: f32 = 0.24;
/// Engine fade-out duration (seconds) on normal shutdown.
const ENVELOPE_FADE_OUT_SECS: f32 = 0.48;
/// Engine fade-out duration (seconds) when a classic `ET_MOVER` script stops its loop.
const CLASSIC_FADE_OUT_SECS: f32 = 0.38;
/// Fast fade-out duration (seconds) when a vehicle explodes into a wreck.
const DESTROYED_FADE_OUT_SECS: f32 = 0.14;

/// Seconds a Native vehicle keeps idling after the driver hops out and it comes to rest,
/// so quick seat swaps or engineer repairs don't slam the engine off and back on.
const NATIVE_IDLE_GRACE_SECS: f32 = 2.8;
/// Seconds a classic `ET_MOVER` holds its engine envelope across single-frame script handoffs
/// (`stopsound` -> `playsound`) before beginning its smooth fade-out.
const CLASSIC_HANDOFF_GRACE_SECS: f32 = 0.22;

/// Minimum cooldown (seconds) between synthesized `revup` / `revdown` transition cues.
const REV_CUE_COOLDOWN_SECS: f32 = 2.8;

/// 4-speed simulated truck gearbox upper speed fractions (`0..=1`).
const TRUCK_GEAR_MAX: [f32; 4] = [0.26, 0.50, 0.76, 1.00];
/// Downshift hysteresis margin so the truck gearbox never hunts between two gears.
const TRUCK_GEAR_HYSTERESIS: f32 = 0.06;
/// Duration (seconds) of the torque/RPM dip on an upshift.
const TRUCK_SHIFT_DIP_SECS: f32 = 0.14;

/// High-level vehicle audio profile shared by Native `ET_VEHICLE` and classic W:ET `ET_MOVER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VehicleAudioArchetype {
    Tank,
    Truck,
    Generic,
}

impl VehicleAudioArchetype {
    #[must_use]
    pub const fn from_vehicle_type(vtype: VehicleType) -> Self {
        match vtype {
            VehicleType::Tank => Self::Tank,
            VehicleType::TransportTruck => Self::Truck,
        }
    }

    #[must_use]
    pub const fn from_audio_profile(profile: VehicleAudioProfile) -> Self {
        match profile {
            VehicleAudioProfile::Tank => Self::Tank,
            VehicleAudioProfile::Truck => Self::Truck,
            VehicleAudioProfile::Generic => Self::Generic,
        }
    }

    #[must_use]
    pub const fn tuning(self) -> EngineTuning {
        match self {
            Self::Tank => TANK_ENGINE_TUNING,
            Self::Truck => TRUCK_ENGINE_TUNING,
            Self::Generic => GENERIC_ENGINE_TUNING,
        }
    }
}

/// Static engine sound tuning curves for one [`VehicleAudioArchetype`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineTuning {
    /// Reference top speed (Quake units/sec) for Native drivable vehicles.
    pub native_ref_speed: f32,
    /// Baseline reference speed (Quake units/sec) for classic scripted `ET_MOVER` vehicles.
    pub classic_ref_speed: f32,
    /// Hull yaw rate (deg/sec) that produces full neutral-steer load (`0` = wheeled).
    pub pivot_yaw_ref_deg_per_sec: f32,
    pub rpm_rise_rate: f32,
    pub rpm_fall_rate: f32,
    pub load_rise_rate: f32,
    pub load_fall_rate: f32,
    pub drive_rise_rate: f32,
    pub drive_fall_rate: f32,
    pub idle_speed_min: f32,
    pub idle_speed_max: f32,
    pub move_speed_min: f32,
    pub move_speed_max: f32,
    pub cutoff_idle_hz: f32,
    pub cutoff_load_hz: f32,
    pub cabin_cutoff_hz: f32,
    pub base_gain: f32,
    pub has_gears: bool,
}

pub const TANK_ENGINE_TUNING: EngineTuning = EngineTuning {
    native_ref_speed: TANK_SPEC.max_forward_speed,
    classic_ref_speed: 95.0,
    pivot_yaw_ref_deg_per_sec: TANK_SPEC.turn_rate_deg_per_sec,
    rpm_rise_rate: 2.6,
    rpm_fall_rate: 1.8,
    load_rise_rate: 4.5,
    load_fall_rate: 2.8,
    drive_rise_rate: 3.2,
    drive_fall_rate: 2.2,
    idle_speed_min: 0.92,
    idle_speed_max: 1.16,
    move_speed_min: 0.78,
    move_speed_max: 1.28,
    cutoff_idle_hz: 4_500.0,
    cutoff_load_hz: 16_000.0,
    cabin_cutoff_hz: 4_800.0,
    base_gain: 0.96,
    has_gears: false,
};

pub const TRUCK_ENGINE_TUNING: EngineTuning = EngineTuning {
    native_ref_speed: TRANSPORT_TRUCK_SPEC.max_forward_speed,
    classic_ref_speed: 145.0,
    pivot_yaw_ref_deg_per_sec: 0.0,
    rpm_rise_rate: 4.2,
    rpm_fall_rate: 2.9,
    load_rise_rate: 5.5,
    load_fall_rate: 3.4,
    drive_rise_rate: 3.8,
    drive_fall_rate: 2.5,
    idle_speed_min: 0.94,
    idle_speed_max: 1.18,
    move_speed_min: 0.76,
    move_speed_max: 1.34,
    cutoff_idle_hz: 4_200.0,
    cutoff_load_hz: 16_500.0,
    cabin_cutoff_hz: 5_400.0,
    base_gain: 0.90,
    has_gears: true,
};

pub const GENERIC_ENGINE_TUNING: EngineTuning = EngineTuning {
    native_ref_speed: 160.0,
    classic_ref_speed: 110.0,
    pivot_yaw_ref_deg_per_sec: 45.0,
    rpm_rise_rate: 3.0,
    rpm_fall_rate: 2.2,
    load_rise_rate: 4.0,
    load_fall_rate: 2.6,
    drive_rise_rate: 3.0,
    drive_fall_rate: 2.2,
    idle_speed_min: 0.92,
    idle_speed_max: 1.14,
    move_speed_min: 0.84,
    move_speed_max: 1.24,
    cutoff_idle_hz: 2_200.0,
    cutoff_load_hz: 14_000.0,
    cabin_cutoff_hz: 4_200.0,
    base_gain: 0.85,
    has_gears: false,
};

impl EngineTuning {
    /// Derive engine synthesis tuning from any data-driven [`VehicleDefinition`] +
    /// [`DynamicVehicleSpec`]. Built-in `tank` and `transport_truck` match [`TANK_ENGINE_TUNING`]
    /// and [`TRUCK_ENGINE_TUNING`] exactly; custom definitions calibrate RPM/speed reference,
    /// tracked neutral-steer load, and simulated gearbox from their handling & `[audio]` fields.
    #[must_use]
    pub fn for_definition(def: &VehicleDefinition, spec: &DynamicVehicleSpec) -> Self {
        let profile = def.effective_audio_profile();
        let mut tuning = VehicleAudioArchetype::from_audio_profile(profile).tuning();
        if spec.max_forward_speed.is_finite() && spec.max_forward_speed > 0.0 {
            tuning.native_ref_speed = spec.max_forward_speed;
        }
        tuning.pivot_yaw_ref_deg_per_sec = if spec.tracked {
            spec.turn_rate_deg_per_sec.max(1.0)
        } else {
            0.0
        };
        tuning.has_gears = def.audio.has_gears.unwrap_or(match profile {
            VehicleAudioProfile::Truck => true,
            VehicleAudioProfile::Tank => false,
            VehicleAudioProfile::Generic => !spec.tracked,
        });
        tuning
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
    /// Optional continuous track clatter or tyre roll loop layer (`[audio] track_or_tyre_loop`).
    pub track_or_tyre_path: Option<String>,
    /// Optional turret traverse spin loop (`[audio] turret_spin`).
    pub turret_spin_path: Option<String>,
    /// Optional turret traverse stop cue (`[audio] turret_stop`).
    pub turret_stop_path: Option<String>,
    /// Optional suspension landing impact cue (`[audio] suspension_thump`).
    pub suspension_thump_path: Option<String>,
    /// `true` when the incoming classic loop path explicitly named a move/drive loop.
    pub is_move_hint: bool,
}

impl VehicleLoopSpec {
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
                track_or_tyre_path: None,
                turret_spin_path: Some(SOUND_TANK_TURRET_SPIN.to_owned()),
                turret_stop_path: Some(SOUND_TANK_TURRET_STOP.to_owned()),
                suspension_thump_path: Some(SOUND_VEHICLE_SUSPENSION_THUMP.to_owned()),
                is_move_hint: false,
            },
            VehicleType::TransportTruck => Self {
                archetype: VehicleAudioArchetype::Truck,
                idle_path: SOUND_TRUCK_IDLE.to_owned(),
                move_path: Some(SOUND_TRUCK_MOVE.to_owned()),
                revup_path: Some(SOUND_TRUCK_REVUP.to_owned()),
                revdown_path: Some(SOUND_TRUCK_REVDOWN.to_owned()),
                track_or_tyre_path: None,
                turret_spin_path: None,
                turret_stop_path: None,
                suspension_thump_path: Some(SOUND_VEHICLE_SUSPENSION_THUMP.to_owned()),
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

        Self {
            archetype,
            idle_path,
            move_path,
            revup_path,
            revdown_path,
            track_or_tyre_path: def.audio.track_or_tyre_loop.clone(),
            turret_spin_path,
            turret_stop_path,
            suspension_thump_path,
            is_move_hint: false,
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
            track_or_tyre_path: None,
            turret_spin_path: None,
            turret_stop_path: None,
            suspension_thump_path: None,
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
            track_or_tyre_path: None,
            turret_spin_path: None,
            turret_stop_path: None,
            suspension_thump_path: None,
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
            track_or_tyre_path: None,
            turret_spin_path: None,
            turret_stop_path: None,
            suspension_thump_path: None,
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

/// Inputs sampled per render frame for one vehicle engine.
#[derive(Debug, Clone, Copy)]
pub struct EngineTickInput {
    /// Render frame delta in seconds (clamped internally to `0..=0.1`).
    pub dt: f32,
    /// Whether the vehicle wants its engine running this frame.
    pub active_demand: bool,
    /// `true` if the vehicle was destroyed (fast fade under the explosion).
    pub destroyed: bool,
    /// Non-negative linear speed (Quake units/sec).
    pub speed_qu: f32,
    /// Absolute hull yaw rate (degrees/sec), driving tank neutral-steer load.
    pub yaw_rate_deg_per_sec: f32,
    /// Classic `ET_MOVER` hint: `Some(true)` = move loop active, `Some(false)` = idle loop active.
    pub server_move_hint: Option<bool>,
    /// Linear volume multiplier (classic `onFireStart / 255`, Native `1.0`).
    pub volume_scale: f32,
    /// `true` when the listener is seated in an enclosed seat in first-person perspective.
    pub enclosed_first_person: bool,
    /// Clamped Doppler pitch factor (`1.0` when seated or stationary).
    pub doppler_factor: f32,
}

/// Per-frame evaluated audio parameters for one vehicle engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineMixOutput {
    /// Linear gain for the idle loop layer (`0..=1`).
    pub idle_gain: f32,
    /// Linear gain for the move/load loop layer (`0..=1`).
    pub move_gain: f32,
    /// Linear gain when operating in single-layer mode (no companion move WAV available).
    pub single_gain: f32,
    /// Linear gain for the optional continuous track-clatter / tyre-roll loop layer (`0..=1`).
    pub surface_roll_gain: f32,
    /// Playback speed/pitch factor for the idle loop layer.
    pub idle_speed: f64,
    /// Playback speed/pitch factor for the move/load loop layer.
    pub move_speed: f64,
    /// Playback speed/pitch factor for the optional continuous track/tyre roll layer.
    pub surface_roll_speed: f64,
    /// Target lowpass cutoff (Hz) combining throttle brightness and enclosed cabin warmth.
    pub muffle_cutoff_hz: f32,
    /// Spatial stereo panning threshold (`0.25` enclosed 1P cabin, `1.0` exterior).
    pub panning_threshold: f32,
    /// Whether to fire a `revup` one-shot this frame (Native vehicles only).
    pub trigger_revup: bool,
    /// Whether to fire a `revdown` one-shot this frame (Native vehicles only).
    pub trigger_revdown: bool,
    /// `true` once the engine has faded completely silent and can despawn its emitters.
    pub is_silent: bool,
}

/// Exponential smoothing helper (`1 - exp(-rate * dt)`), frame-rate independent.
#[inline]
fn exp_alpha(rate: f32, dt: f32) -> f32 {
    if dt <= 0.0 || rate <= 0.0 {
        0.0
    } else {
        1.0 - (-rate * dt).exp()
    }
}

/// Exponentially approaches `target` from `current` with separate rise and fall rates.
#[inline]
fn smooth_asym(current: f32, target: f32, rise_rate: f32, fall_rate: f32, dt: f32) -> f32 {
    let rate = if target > current {
        rise_rate
    } else {
        fall_rate
    };
    current + (target - current) * exp_alpha(rate, dt)
}

/// Stateful per-vehicle engine audio model driving RPM, load, gears, lope, and fade envelopes.
#[derive(Debug, Clone)]
pub struct EngineAudioModel {
    archetype: VehicleAudioArchetype,
    tuning: EngineTuning,
    is_classic: bool,
    /// Adaptive reference speed for classic `ET_MOVER` vehicles whose top speed is map-defined.
    ref_speed: f32,
    /// Master engine fade envelope (`0.0 = off`, `1.0 = running`).
    envelope: f32,
    /// Remaining idle hold grace (seconds) after `active_demand` drops.
    idle_grace_secs: f32,
    /// Smoothed linear speed (Quake units/sec) to filter 20 Hz snapshot steps.
    smooth_speed: f32,
    /// Previous smoothed speed for acceleration estimation.
    prev_smooth_speed: f32,
    /// Virtual normalized engine RPM (`0.0 = idle`, `1.0 = redline`).
    rpm: f32,
    /// Normalized throttle/acceleration load (`0.0 = coast/idle`, `1.0 = full throttle`).
    load: f32,
    /// Smooth crossfade position (`0.0 = idle`, `1.0 = full move/drive`).
    drive_mix: f32,
    /// Current simulated gear index (`0..4`, used when `tuning.has_gears`).
    gear: usize,
    /// Remaining torque/RPM dip timer on an upshift (seconds).
    shift_dip_secs: f32,
    /// Elapsed phase clock (seconds) for subtle organic lope oscillators.
    lope_clock: f32,
    /// Deterministic per-entity phase seed (`0..TAU`).
    lope_seed: f32,
    /// Cooldown (seconds) before emitting another synthesized `revup` / `revdown` cue.
    rev_cooldown_secs: f32,
    /// Transient impulse added when a classic map script fires `revup` / `revdown`.
    script_rev_nudge: f32,
    /// Previous frame's effective running state for transition cue edge detection.
    was_running: bool,
}

impl EngineAudioModel {
    /// Creates a new engine model seeded by `entity_num` so nearby vehicles never lope in unison.
    #[must_use]
    pub fn new(archetype: VehicleAudioArchetype, is_classic: bool, entity_num: i32) -> Self {
        Self::with_tuning(archetype, archetype.tuning(), is_classic, entity_num)
    }

    /// Creates a new engine model with an explicit [`EngineTuning`] derived from a
    /// [`VehicleDefinition`] (#168).
    #[must_use]
    pub fn with_tuning(
        archetype: VehicleAudioArchetype,
        tuning: EngineTuning,
        is_classic: bool,
        entity_num: i32,
    ) -> Self {
        let ref_speed = if is_classic {
            tuning.classic_ref_speed
        } else {
            tuning.native_ref_speed
        };
        // Hash entity number into `[0, TAU)` for per-vehicle lope phase offset.
        let hash = (entity_num as u32).wrapping_mul(2_654_435_761);
        let lope_seed = (hash as f32 / u32::MAX as f32) * TAU;
        Self {
            archetype,
            tuning,
            is_classic,
            ref_speed,
            envelope: 0.0,
            idle_grace_secs: 0.0,
            smooth_speed: 0.0,
            prev_smooth_speed: 0.0,
            rpm: 0.0,
            load: 0.0,
            drive_mix: 0.0,
            gear: 0,
            shift_dip_secs: 0.0,
            lope_clock: 0.0,
            lope_seed,
            rev_cooldown_secs: 0.0,
            script_rev_nudge: 0.0,
            was_running: false,
        }
    }

    /// Updates the archetype if a classic mover upgrades from generic to Tank/Truck.
    pub fn set_archetype(&mut self, archetype: VehicleAudioArchetype) {
        if self.archetype != archetype {
            self.set_tuning(archetype, archetype.tuning());
        }
    }

    /// Updates both archetype and explicit [`EngineTuning`] (used when a Native vehicle definition
    /// changes or custom tuning is applied).
    pub fn set_tuning(&mut self, archetype: VehicleAudioArchetype, tuning: EngineTuning) {
        if self.archetype != archetype || self.tuning != tuning {
            self.archetype = archetype;
            self.tuning = tuning;
            self.ref_speed = if self.is_classic {
                self.ref_speed.max(tuning.classic_ref_speed)
            } else {
                tuning.native_ref_speed
            };
        }
    }

    /// Active [`EngineTuning`] curves for this engine.
    #[must_use]
    pub const fn tuning(&self) -> EngineTuning {
        self.tuning
    }

    /// Nudges RPM/load when a classic map script plays `revup` or `revdown`.
    pub fn notify_script_rev(&mut self, cue: VehicleRevCue) {
        match cue {
            VehicleRevCue::RevUp => {
                self.script_rev_nudge = 0.45;
                self.idle_grace_secs = self.idle_grace_secs.max(0.65);
            }
            VehicleRevCue::RevDown => {
                self.script_rev_nudge = -0.35;
            }
        }
    }

    /// Clears the idle-hold grace window so an explicit `StopEntity` begins fading out at once.
    pub fn force_stop(&mut self) {
        self.idle_grace_secs = 0.0;
    }

    /// Current master envelope (`0..=1`).
    #[must_use]
    pub const fn envelope(&self) -> f32 {
        self.envelope
    }

    /// Current virtual normalized RPM (`0..=1`).
    #[must_use]
    pub const fn rpm(&self) -> f32 {
        self.rpm
    }

    /// Current simulated gear (`0..4`).
    #[must_use]
    pub const fn gear(&self) -> usize {
        self.gear
    }

    /// Advances the engine model by `input.dt` seconds and produces live mix parameters.
    pub fn tick(&mut self, input: EngineTickInput) -> EngineMixOutput {
        let dt = if input.dt.is_finite() {
            input.dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let tuning = self.tuning;
        let raw_speed = if input.speed_qu.is_finite() {
            input.speed_qu.abs()
        } else {
            0.0
        };
        let raw_yaw_rate = if input.yaw_rate_deg_per_sec.is_finite() {
            input.yaw_rate_deg_per_sec.abs()
        } else {
            0.0
        };

        // Cooldowns and lope clock.
        self.rev_cooldown_secs = (self.rev_cooldown_secs - dt).max(0.0);
        self.shift_dip_secs = (self.shift_dip_secs - dt).max(0.0);
        self.lope_clock = (self.lope_clock + dt) % 10_000.0;
        self.script_rev_nudge *= (-2.2 * dt).exp();

        // Smooth speed to eliminate 20 Hz snapshot quantization spikes.
        let speed_smooth_rate = if self.is_classic { 8.0 } else { 14.0 };
        self.prev_smooth_speed = self.smooth_speed;
        self.smooth_speed += (raw_speed - self.smooth_speed) * exp_alpha(speed_smooth_rate, dt);

        // Classic map vehicles have map-scripted speeds: adapt upward gently if faster than baseline.
        if self.is_classic && self.smooth_speed > self.ref_speed {
            self.ref_speed =
                (self.ref_speed + (self.smooth_speed - self.ref_speed) * 0.25).min(600.0);
        }

        // Envelope & idle-down grace state machine.
        if input.destroyed {
            self.idle_grace_secs = 0.0;
        } else if input.active_demand {
            self.idle_grace_secs = if self.is_classic {
                CLASSIC_HANDOFF_GRACE_SECS
            } else {
                NATIVE_IDLE_GRACE_SECS
            };
        } else {
            self.idle_grace_secs = (self.idle_grace_secs - dt).max(0.0);
        }

        let engine_powered =
            !input.destroyed && (input.active_demand || self.idle_grace_secs > 0.0);
        let prev_envelope = self.envelope;
        if engine_powered {
            let step = if ENVELOPE_FADE_IN_SECS > 0.0 {
                dt / ENVELOPE_FADE_IN_SECS
            } else {
                1.0
            };
            self.envelope = (self.envelope + step).min(1.0);
        } else {
            let fade_secs = if input.destroyed {
                DESTROYED_FADE_OUT_SECS
            } else if self.is_classic {
                CLASSIC_FADE_OUT_SECS
            } else {
                ENVELOPE_FADE_OUT_SECS
            };
            let step = if fade_secs > 0.0 { dt / fade_secs } else { 1.0 };
            self.envelope = (self.envelope - step).max(0.0);
        }

        let speed_norm = (self.smooth_speed / self.ref_speed.max(1.0)).clamp(0.0, 1.25);
        let speed_clamped = speed_norm.min(1.0);
        let pivot_norm = if tuning.pivot_yaw_ref_deg_per_sec > 0.0 {
            (raw_yaw_rate / tuning.pivot_yaw_ref_deg_per_sec).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // Longitudinal acceleration -> throttle effort vs overrun/coasting.
        let accel = if dt > 1e-4 {
            (self.smooth_speed - self.prev_smooth_speed) / dt
        } else {
            0.0
        };
        let accel_norm = (accel / (self.ref_speed * 0.9).max(1.0)).clamp(-1.0, 1.0);
        let move_hint_boost = match input.server_move_hint {
            Some(true) => 0.45,
            Some(false) | None => 0.0,
        };

        // Gear shift simulation for wheeled trucks.
        let (gear_rpm, shift_dip) = if tuning.has_gears {
            self.update_gearbox(speed_clamped)
        } else {
            (speed_clamped, 0.0)
        };

        let raw_load_target = if engine_powered {
            let accel_load = accel_norm.max(0.0) * 0.78;
            let cruise_load = speed_clamped * 0.42;
            let pivot_load = pivot_norm * 0.65;
            let decel_cut = (-accel_norm).max(0.0) * 0.35;
            (accel_load
                .max(cruise_load)
                .max(pivot_load)
                .max(move_hint_boost * 0.6)
                + self.script_rev_nudge
                - decel_cut
                - shift_dip * 0.35)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.load = smooth_asym(
            self.load,
            raw_load_target,
            tuning.load_rise_rate,
            tuning.load_fall_rate,
            dt,
        );

        let raw_rpm_target = if engine_powered {
            let base_rpm = if tuning.has_gears {
                gear_rpm.max(self.load * 0.35)
            } else {
                speed_clamped.max(pivot_norm * 0.72).max(move_hint_boost)
            };
            (base_rpm + self.load * 0.22 + self.script_rev_nudge - shift_dip * 0.25).clamp(0.0, 1.0)
        } else {
            // Engine winding down during shutdown.
            0.0
        };
        self.rpm = smooth_asym(
            self.rpm,
            raw_rpm_target,
            tuning.rpm_rise_rate,
            tuning.rpm_fall_rate,
            dt,
        );

        // Smooth drive crossfade (0 = pure idle, 1 = full move layer).
        let drive_target = if engine_powered {
            let motion = (speed_clamped * 1.45)
                .max(pivot_norm * 0.90)
                .max(self.load * 0.65)
                .max(move_hint_boost);
            smoothstep(0.04, 0.55, motion)
        } else {
            0.0
        };
        self.drive_mix = smooth_asym(
            self.drive_mix,
            drive_target,
            tuning.drive_rise_rate,
            tuning.drive_fall_rate,
            dt,
        );

        // Subtle dual-frequency organic lope (strongest at idle, fades out at high RPM) so
        // short stock loops never sound mechanically locked.
        let lope_weight = (1.0 - self.rpm * 0.7).clamp(0.25, 1.0);
        let lope_a = (self.lope_clock * 0.73 * TAU + self.lope_seed).sin();
        let lope_b = (self.lope_clock * 1.31 * TAU + self.lope_seed * 1.7).sin();
        let lope_pitch = 1.0 + (lope_a * 0.006 + lope_b * 0.0035) * lope_weight;
        let lope_gain = 1.0 + (lope_a * 0.018 + lope_b * 0.012) * lope_weight;

        // Shutdown pitch sag: as envelope falls after power cuts, droop pitch slightly.
        let shutdown_sag = if !engine_powered && self.envelope > 0.0 {
            0.84 + 0.16 * self.envelope
        } else {
            1.0
        };

        let doppler = if input.doppler_factor.is_finite() {
            input.doppler_factor.clamp(DOPPLER_MIN, DOPPLER_MAX)
        } else {
            1.0
        };

        let idle_speed_base = lerp(tuning.idle_speed_min, tuning.idle_speed_max, self.rpm)
            * lope_pitch
            * shutdown_sag;
        let move_speed_base = lerp(
            tuning.move_speed_min,
            tuning.move_speed_max,
            (self.rpm * 0.85 + self.load * 0.15).clamp(0.0, 1.0),
        ) * lope_pitch
            * shutdown_sag;

        let idle_speed = f64::from((idle_speed_base * doppler).clamp(0.55, 1.75));
        let move_speed = f64::from((move_speed_base * doppler).clamp(0.55, 1.75));

        // Equal-power crossfade between idle and move loops, with a slight idle floor so the
        // engine fundamental stays anchored under heavy load.
        let angle = self.drive_mix.clamp(0.0, 1.0) * FRAC_PI_2;
        let idle_weight = (angle.cos() * 0.82 + 0.18).clamp(0.0, 1.0);
        let move_weight = angle.sin() * (0.78 + 0.28 * self.load);

        let vol_scale = if input.volume_scale.is_finite() {
            input.volume_scale.clamp(0.0, 1.25)
        } else {
            1.0
        };
        let perspective_gain = if input.enclosed_first_person {
            0.92
        } else {
            1.0
        };
        let master = self.envelope * tuning.base_gain * vol_scale * perspective_gain * lope_gain;

        let idle_gain = (master * idle_weight * 0.88).clamp(0.0, 1.0);
        let move_gain = (master * move_weight).clamp(0.0, 1.0);
        let single_gain = (master * (0.76 + 0.24 * self.drive_mix.max(self.load))).clamp(0.0, 1.0);
        // Track clatter / tyre rolling loop scales with linear speed (plus neutral-steer pivot for
        // tracked vehicles), remaining silent when parked.
        let surface_motion = smoothstep(0.04, 0.40, speed_clamped.max(pivot_norm * 0.75));
        let surface_roll_gain = (master * surface_motion * 0.58).clamp(0.0, 1.0);
        let surface_roll_speed = f64::from(
            (lerp(0.76, 1.32, speed_clamped.max(pivot_norm * 0.7)) * doppler).clamp(0.55, 1.75),
        );

        // Log-frequency lowpass sweep with RPM/load, capped warmer inside enclosed 1P cabins.
        let brightness = (self.rpm * 0.55 + self.load * 0.45).clamp(0.0, 1.0);
        let mut cutoff = tuning.cutoff_idle_hz
            * (tuning.cutoff_load_hz / tuning.cutoff_idle_hz).powf(brightness);
        if input.enclosed_first_person {
            cutoff = cutoff.min(tuning.cabin_cutoff_hz);
        }
        let muffle_cutoff_hz = cutoff.clamp(250.0, NO_MUFFLE_CUTOFF_HZ);
        let panning_threshold = if input.enclosed_first_person {
            0.25
        } else {
            1.0
        };

        // Synthesized transition cues for Native vehicles only (classic scripts play their own).
        // `tank_revup.wav` / `truck_revup.wav` are engine startup cues — only fire on genuine
        // cold start from off, never repeatedly on stop-and-go driving while already running.
        let mut trigger_revup = false;
        let mut trigger_revdown = false;
        if !self.is_classic && !input.destroyed && self.rev_cooldown_secs <= 0.0 {
            let cold_start = engine_powered && !self.was_running && prev_envelope < 0.08;
            let shutting_down = !engine_powered && self.was_running && prev_envelope > 0.45;
            if cold_start {
                trigger_revup = true;
                self.rev_cooldown_secs = REV_CUE_COOLDOWN_SECS;
            } else if shutting_down {
                trigger_revdown = true;
                self.rev_cooldown_secs = REV_CUE_COOLDOWN_SECS;
            }
        }
        self.was_running = engine_powered;

        let is_silent = !engine_powered && self.envelope <= 0.001;

        EngineMixOutput {
            idle_gain,
            move_gain,
            single_gain,
            surface_roll_gain,
            idle_speed,
            move_speed,
            surface_roll_speed,
            muffle_cutoff_hz,
            panning_threshold,
            trigger_revup,
            trigger_revdown,
            is_silent,
        }
    }

    fn update_gearbox(&mut self, speed_clamped: f32) -> (f32, f32) {
        if self.gear + 1 < TRUCK_GEAR_MAX.len() && speed_clamped > TRUCK_GEAR_MAX[self.gear] {
            self.gear += 1;
            self.shift_dip_secs = TRUCK_SHIFT_DIP_SECS;
        } else if self.gear > 0
            && speed_clamped < (TRUCK_GEAR_MAX[self.gear - 1] - TRUCK_GEAR_HYSTERESIS).max(0.0)
        {
            self.gear -= 1;
        }

        let gear_min = if self.gear == 0 {
            0.0
        } else {
            (TRUCK_GEAR_MAX[self.gear - 1] - 0.08).max(0.0)
        };
        let gear_max = TRUCK_GEAR_MAX[self.gear];
        let span = (gear_max - gear_min).max(0.05);
        let in_gear = ((speed_clamped - gear_min) / span).clamp(0.0, 1.0);
        let gear_rpm = if self.gear == 0 {
            in_gear * 0.92
        } else {
            0.34 + in_gear * 0.64
        };
        let dip = (self.shift_dip_secs / TRUCK_SHIFT_DIP_SECS).clamp(0.0, 1.0);
        (gear_rpm, dip)
    }
}

/// Computes a subtle clamped Doppler pitch multiplier from listener & source positions/velocities.
/// Coordinates may be in either ET Z-up or Bevy Y-up as long as both share the same unit scale
/// (Quake units, 32 u/m).
#[must_use]
pub fn doppler_pitch_factor(
    listener_pos: [f32; 3],
    listener_vel: [f32; 3],
    source_pos: [f32; 3],
    source_vel: [f32; 3],
) -> f32 {
    let dx = source_pos[0] - listener_pos[0];
    let dy = source_pos[1] - listener_pos[1];
    let dz = source_pos[2] - listener_pos[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if !dist_sq.is_finite() || dist_sq < 4.0 {
        return 1.0;
    }
    let inv_dist = dist_sq.sqrt().recip();
    let nx = dx * inv_dist;
    let ny = dy * inv_dist;
    let nz = dz * inv_dist;
    // Positive radial closing speed = source moving toward listener (higher pitch).
    let v_rel = (listener_vel[0] - source_vel[0]) * nx
        + (listener_vel[1] - source_vel[1]) * ny
        + (listener_vel[2] - source_vel[2]) * nz;
    if !v_rel.is_finite() {
        return 1.0;
    }
    let clamped_rel = v_rel.clamp(-500.0, 500.0);
    (SPEED_OF_SOUND_QU / (SPEED_OF_SOUND_QU - clamped_rel)).clamp(DOPPLER_MIN, DOPPLER_MAX)
}

/// Output of one frame of [`TurretAudioModel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurretAudioOutput {
    pub spin_gain: f32,
    pub spin_speed: f64,
    pub trigger_start: bool,
    pub trigger_stop: bool,
    pub is_silent: bool,
}

/// Hysteresis + fade model for tank main turret hydraulic traverse audio.
#[derive(Debug, Clone, Default)]
pub struct TurretAudioModel {
    spinning: bool,
    hold_secs: f32,
    envelope: f32,
    cue_cooldown_secs: f32,
    smooth_rate: f32,
}

impl TurretAudioModel {
    const START_RATE_DEG_PER_SEC: f32 = 9.0;
    const STOP_RATE_DEG_PER_SEC: f32 = 3.5;
    const HOLD_WINDOW_SECS: f32 = 0.11;
    const FADE_IN_SECS: f32 = 0.08;
    const FADE_OUT_SECS: f32 = 0.15;
    const CUE_COOLDOWN_SECS: f32 = 0.35;

    /// Whether the turret traverse loop is completely silent.
    #[must_use]
    pub const fn is_silent(&self) -> bool {
        !self.spinning && self.envelope <= 0.001
    }

    pub fn tick(
        &mut self,
        dt: f32,
        yaw_rate_deg_per_sec: f32,
        enabled: bool,
        enclosed_first_person: bool,
    ) -> TurretAudioOutput {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let rate = if yaw_rate_deg_per_sec.is_finite() && enabled {
            yaw_rate_deg_per_sec.abs()
        } else {
            0.0
        };
        self.cue_cooldown_secs = (self.cue_cooldown_secs - dt).max(0.0);
        self.smooth_rate += (rate - self.smooth_rate) * exp_alpha(12.0, dt);

        let mut trigger_start = false;
        let mut trigger_stop = false;
        if !enabled {
            self.spinning = false;
            self.hold_secs = 0.0;
        } else if self.spinning {
            if self.smooth_rate >= Self::STOP_RATE_DEG_PER_SEC {
                self.hold_secs = Self::HOLD_WINDOW_SECS;
            } else {
                self.hold_secs = (self.hold_secs - dt).max(0.0);
                if self.hold_secs <= 0.0 {
                    self.spinning = false;
                    if self.cue_cooldown_secs <= 0.0 {
                        trigger_stop = true;
                        self.cue_cooldown_secs = Self::CUE_COOLDOWN_SECS;
                    }
                }
            }
        } else if self.smooth_rate >= Self::START_RATE_DEG_PER_SEC {
            self.spinning = true;
            self.hold_secs = Self::HOLD_WINDOW_SECS;
            if self.cue_cooldown_secs <= 0.0 {
                trigger_start = true;
                self.cue_cooldown_secs = Self::CUE_COOLDOWN_SECS;
            }
        }

        if self.spinning {
            self.envelope = (self.envelope + dt / Self::FADE_IN_SECS).min(1.0);
        } else {
            self.envelope = (self.envelope - dt / Self::FADE_OUT_SECS).max(0.0);
        }

        let norm = (self.smooth_rate / TANK_SPEC.turret_slew_deg_per_sec.max(1.0)).clamp(0.0, 1.0);
        let gain_scale = if enclosed_first_person { 0.42 } else { 0.36 };
        let spin_gain = (self.envelope * gain_scale * (0.65 + 0.35 * norm)).clamp(0.0, 1.0);
        let spin_speed = f64::from(lerp(0.90, 1.12, norm));
        let is_silent = !self.spinning && self.envelope <= 0.001;

        TurretAudioOutput {
            spin_gain,
            spin_speed,
            trigger_start,
            trigger_stop,
            is_silent,
        }
    }
}

/// Detects sharp vertical landing/bump impulses to trigger a low-pitched chassis thump.
#[derive(Debug, Clone, Default)]
pub struct SuspensionThumpModel {
    prev_vel_z: Option<f32>,
    cooldown_secs: f32,
}

impl SuspensionThumpModel {
    const MIN_IMPULSE_QU_PER_SEC: f32 = 95.0;
    const MAX_IMPULSE_QU_PER_SEC: f32 = 320.0;
    const COOLDOWN_SECS: f32 = 0.45;

    /// Returns `Some((gain, speed))` when the chassis absorbs a landing/bump impulse.
    pub fn tick(&mut self, dt: f32, vel_z: f32, enabled: bool) -> Option<(f32, f64)> {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        self.cooldown_secs = (self.cooldown_secs - dt).max(0.0);
        if !enabled || !vel_z.is_finite() {
            self.prev_vel_z = None;
            return None;
        }
        let prev = self.prev_vel_z.replace(vel_z)?;
        // Positive delta from downward motion (landing/compression bottom-out).
        let impulse = vel_z - prev;
        if prev < -45.0 && impulse >= Self::MIN_IMPULSE_QU_PER_SEC && self.cooldown_secs <= 0.0 {
            self.cooldown_secs = Self::COOLDOWN_SECS;
            let strength = ((impulse - Self::MIN_IMPULSE_QU_PER_SEC)
                / (Self::MAX_IMPULSE_QU_PER_SEC - Self::MIN_IMPULSE_QU_PER_SEC))
                .clamp(0.0, 1.0);
            let gain = lerp(0.24, 0.65, strength);
            let speed = f64::from(lerp(0.66, 0.56, strength));
            Some((gain, speed))
        } else {
            None
        }
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
