//! Unified continuous vehicle engine and mechanical audio system for both original W:ET
//! scripted vehicles (`ET_MOVER` tanks, trucks, tugs, custom vehicles) and ETGold Native
//! drivable vehicles (`ET_VEHICLE`).
//!
//! Replaces single-file binary idle/move swaps with:
//! - Dual-layer equal-power idle <-> move crossfading (gracefully degrading to single-layer when a
//!   custom map only provides one loop WAV)
//! - Smooth fade-in/out envelopes and idle-down grace periods (never hard-despawning active audio)
//! - Continuous per-frame virtual RPM, throttle/acceleration load, tank neutral-steer pivot load,
//!   4-speed simulated truck gearbox, subtle organic idle lope, random start phase, and clamped
//!   Doppler shift via live `PlaybackSettings::speed`
//! - Dynamic load-driven lowpass tone filtering, enclosed 1P cabin perspective warmth/narrowing,
//!   and mild distance air-absorption via `SpatialBasicNode` + `EmitterMuffleCutoff`
//! - Native start-up / shutdown (`*_start` / `*_stop`) and throttle (`revup`/`revdown`)
//!   one-shots, turret hydraulic traverse audio, optional track/tyre surface roll loops, and
//!   suspension landing thumps, all on the dedicated `VehicleSpatialPool` voice pool.

mod emitters;
mod model;
mod state;
mod system;
#[cfg(test)]
mod tests;

pub use model::{
    EngineAudioModel, EngineMixOutput, EngineTickInput, EngineTuning, NATIVE_VEHICLE_ENGINE_RANGE,
    SOUND_TANK_IDLE, SOUND_TANK_MOVE, SOUND_TANK_REVDOWN, SOUND_TANK_REVUP, SOUND_TANK_START,
    SOUND_TANK_STOP, SOUND_TANK_TURRET_SPIN, SOUND_TANK_TURRET_START, SOUND_TANK_TURRET_STOP,
    SOUND_TRUCK_IDLE, SOUND_TRUCK_MOVE, SOUND_TRUCK_REVDOWN, SOUND_TRUCK_REVUP, SOUND_TRUCK_START,
    SOUND_TRUCK_STOP, SOUND_VEHICLE_SUSPENSION_THUMP, SUSPENSION_THUMP_RANGE, SuspensionThumpModel,
    TURRET_AUDIO_RANGE, TurretAudioModel, TurretAudioOutput, VehicleAudioArchetype,
    VehicleLoopSpec, VehicleRevCue, classify_vehicle_engine_loop, classify_vehicle_rev_cue,
    doppler_pitch_factor, is_vehicle_engine_loop_path,
};
pub use state::{
    ActiveVehicleEngine, ClassicEngineObservation, VehicleAudioKey, VehicleEngineAudio,
    VehicleEngineFeed,
};
pub use system::update_vehicle_engine_audio;
