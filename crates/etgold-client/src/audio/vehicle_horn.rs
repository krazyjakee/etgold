//! Positional vehicle horn playback (#180).
//!
//! The server raises `VEHICLE_FLAG_HORN` on an `ET_VEHICLE` entity for a short window after each
//! horn blast (`+attack` from a seat with no weapon, or a bot driver calling passengers aboard).
//! Every client with the vehicle in its snapshot plays that vehicle definition's `[audio] horn`
//! sound at the hull on the flag's rising edge. Vehicles without a horn sound stay silent.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::decode_vehicle_def_id;
use etgold_net::vehicle::decode_entity_vehicle_horn;
use etgold_net::{ET_VEHICLE, VehicleNetState};

use super::{AudioBus, PlaySoundEvent};
use crate::bridge::ClientGameSession;
use crate::render::coords::et_to_bevy_pos;
use crate::render::vehicles::ClientVehicleDefs;

/// Audible range (Quake units) of a vehicle horn.
pub const VEHICLE_HORN_RANGE: f32 = 2_400.0;

/// Height (Quake units) above the hull origin the horn plays from (roughly the cab).
const HORN_HEIGHT: f32 = 48.0;

/// Per-snapshot horn flag tracking for [`play_vehicle_horns`].
#[derive(Debug, Default)]
pub struct VehicleHornScratch {
    last_snapshot_time: Option<i32>,
    /// Horn flag of each vehicle in the last handled snapshot.
    sounding: HashMap<i32, bool>,
    /// This snapshot's `(entity_num, horn_flag)` pairs (reused buffer).
    current: Vec<(i32, bool)>,
}

/// Records this snapshot's horn flags in `prev` and returns the vehicles whose horn just started.
/// Vehicles absent from the snapshot are forgotten, so one that re-enters view mid-blast plays it.
fn horn_onsets(prev: &mut HashMap<i32, bool>, current: &[(i32, bool)]) -> Vec<i32> {
    let onsets = current
        .iter()
        .filter(|&&(ent, on)| on && !prev.get(&ent).copied().unwrap_or(false))
        .map(|&(ent, _)| ent)
        .collect();
    prev.clear();
    prev.extend(current.iter().copied());
    onsets
}

/// Plays each vehicle's horn positionally when its networked horn flag rises.
pub fn play_vehicle_horns(
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<ClientVehicleDefs>>,
    mut sound_writer: Option<ResMut<Messages<PlaySoundEvent>>>,
    mut scratch: Local<VehicleHornScratch>,
) {
    let scratch = &mut *scratch;
    let Some(snap) = session.as_deref().and_then(|s| s.cgame.interpolator.snap()) else {
        scratch.last_snapshot_time = None;
        scratch.sounding.clear();
        return;
    };
    // Unchanged snapshot: nothing new (zero work between 20 Hz server snapshots).
    if scratch.last_snapshot_time == Some(snap.server_time) {
        return;
    }
    scratch.last_snapshot_time = Some(snap.server_time);

    scratch.current.clear();
    scratch.current.extend(
        snap.entities
            .iter()
            .filter(|es| es.e_type == ET_VEHICLE)
            .map(|es| (es.number, decode_entity_vehicle_horn(es))),
    );
    let onsets = horn_onsets(&mut scratch.sounding, &scratch.current);
    if onsets.is_empty() {
        return;
    }
    let (Some(session), Some(sounds)) = (session.as_deref(), sound_writer.as_deref_mut()) else {
        return;
    };
    let registry = client_defs
        .as_deref()
        .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
    for es in &snap.entities {
        if es.e_type != ET_VEHICLE || !onsets.contains(&es.number) {
            continue;
        }
        let Some(net) = VehicleNetState::from_entity_state(es) else {
            continue;
        };
        if net.destroyed {
            continue;
        }
        let Some(path) = decode_vehicle_def_id(&net)
            .and_then(|id| registry.get(id))
            .and_then(|def| def.audio.horn.as_deref())
        else {
            continue;
        };
        sounds.write(PlaySoundEvent::Spatial {
            path: path.to_owned(),
            pos: et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, HORN_HEIGHT)),
            volume: 1.0,
            max_distance: VEHICLE_HORN_RANGE,
            bus: AudioBus::Effects,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horn_plays_once_per_rising_edge_and_again_after_reentering_view() {
        let mut prev = HashMap::new();
        let mut step = |current: &[(i32, bool)]| horn_onsets(&mut prev, current);
        // First sight of a vehicle already honking plays it; a quiet one doesn't.
        assert_eq!(step(&[(600, true), (601, false)]), vec![600]);
        // The flag spans several snapshots: no repeat while it stays up.
        assert!(step(&[(600, true), (601, false)]).is_empty());
        // Second vehicle honks; first one's flag drops.
        assert_eq!(step(&[(600, false), (601, true)]), vec![601]);
        // Next blast from the first vehicle is a fresh edge.
        assert_eq!(step(&[(600, true), (601, true)]), vec![600]);
        // Vehicle 600 leaves the snapshot and comes back mid-blast: it plays again.
        assert!(step(&[(601, true)]).is_empty());
        assert_eq!(step(&[(600, true), (601, true)]), vec![600]);
    }
}
