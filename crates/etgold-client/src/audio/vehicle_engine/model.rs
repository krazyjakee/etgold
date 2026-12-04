//! Pure-Rust vehicle engine audio synthesis parameters: path classification for classic W:ET
//! scripted vehicles, virtual RPM / throttle-load / 4-speed gearbox model, equal-power idle-to-move
//! crossfade, organic idle lope, Doppler pitch, dynamic lowpass cutoff, tank turret traverse, and
//! suspension landing thump detection.

mod classify;
mod engine;
mod mechanical;
mod tuning;

pub use classify::{
    NATIVE_VEHICLE_ENGINE_RANGE, SOUND_TANK_IDLE, SOUND_TANK_MOVE, SOUND_TANK_REVDOWN,
    SOUND_TANK_REVUP, SOUND_TANK_START, SOUND_TANK_STOP, SOUND_TANK_TURRET_SPIN,
    SOUND_TANK_TURRET_START, SOUND_TANK_TURRET_STOP, SOUND_TRUCK_IDLE, SOUND_TRUCK_MOVE,
    SOUND_TRUCK_REVDOWN, SOUND_TRUCK_REVUP, SOUND_TRUCK_START, SOUND_TRUCK_STOP,
    SOUND_VEHICLE_SUSPENSION_THUMP, SUSPENSION_THUMP_RANGE, TURRET_AUDIO_RANGE,
    VehicleAudioArchetype, VehicleLoopSpec, VehicleRevCue, classify_vehicle_engine_loop,
    classify_vehicle_rev_cue, is_vehicle_engine_loop_path,
};
pub use engine::{EngineAudioModel, EngineMixOutput, EngineTickInput, doppler_pitch_factor};
pub use mechanical::{SuspensionThumpModel, TurretAudioModel, TurretAudioOutput};
pub use tuning::EngineTuning;
