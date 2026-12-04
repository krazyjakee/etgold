//! Positional looping vehicle horn playback (#180).
//!
//! The server raises `VEHICLE_FLAG_HORN` on an `ET_VEHICLE` entity while the driver holds
//! `+attack` (from a seat with no weapon) or while a bot driver calls passengers aboard. Every
//! client with the vehicle in its snapshot loops that vehicle definition's `[audio] horn` sound
//! positionally at the cab via [`PlaySoundEvent::LoopingEntity`] for as long as the flag stays up,
//! stopping immediately when the flag drops, the vehicle is destroyed, or it leaves the snapshot.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::decode_vehicle_def_id;
use etgold_net::vehicle::decode_entity_vehicle_horn;
use etgold_net::{ET_VEHICLE, VehicleNetState};

use super::PlaySoundEvent;
use crate::bridge::ClientGameSession;
use crate::render::coords::et_to_bevy_pos;
use crate::render::vehicles::ClientVehicleDefs;

/// Audible range (Quake units) of a vehicle horn.
pub const VEHICLE_HORN_RANGE: f32 = 2_400.0;

/// Height (Quake units) above the hull origin the horn plays from (roughly the cab).
const HORN_HEIGHT: f32 = 48.0;

#[derive(Debug, Clone)]
struct ActiveHorn {
    path: String,
    pos: Vec3,
}

/// Per-frame active horn tracking for [`play_vehicle_horns`].
#[derive(Debug, Default)]
pub struct VehicleHornScratch {
    last_snapshot_time: Option<i32>,
    /// Currently sounding vehicle horns keyed by entity number.
    active: HashMap<u16, ActiveHorn>,
    /// Next snapshot's active horns (reused map to compute stopped horns without extra allocs).
    next: HashMap<u16, ActiveHorn>,
}

/// Updates `active` from `next` and returns `(entity_num, path)` entries that just stopped.
fn diff_stopped_horns(
    active: &mut HashMap<u16, ActiveHorn>,
    next: &mut HashMap<u16, ActiveHorn>,
) -> Vec<(u16, String)> {
    let mut stopped = Vec::new();
    for (ent, prev) in active.drain() {
        let still_same = next.get(&ent).is_some_and(|cur| cur.path == prev.path);
        if !still_same {
            stopped.push((ent, prev.path));
        }
    }
    std::mem::swap(active, next);
    stopped
}

/// Drives each honking vehicle's positional looping horn while its networked horn flag is up.
pub fn play_vehicle_horns(
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<ClientVehicleDefs>>,
    mut sound_writer: Option<ResMut<Messages<PlaySoundEvent>>>,
    mut scratch: Local<VehicleHornScratch>,
) {
    let scratch = &mut *scratch;
    let Some(session) = session.as_deref() else {
        if let Some(sounds) = sound_writer.as_deref_mut() {
            for (entity_num, horn) in scratch.active.drain() {
                sounds.write(PlaySoundEvent::LoopingEntity {
                    entity_num,
                    path: horn.path,
                    pos: Vec3::ZERO,
                    volume: 0.0,
                    range: 0.0,
                    active: false,
                });
            }
        } else {
            scratch.active.clear();
        }
        scratch.last_snapshot_time = None;
        return;
    };
    let Some(snap) = session.cgame.interpolator.snap() else {
        if let Some(sounds) = sound_writer.as_deref_mut() {
            for (entity_num, horn) in scratch.active.drain() {
                sounds.write(PlaySoundEvent::LoopingEntity {
                    entity_num,
                    path: horn.path,
                    pos: Vec3::ZERO,
                    volume: 0.0,
                    range: 0.0,
                    active: false,
                });
            }
        } else {
            scratch.active.clear();
        }
        scratch.last_snapshot_time = None;
        return;
    };

    if scratch.last_snapshot_time != Some(snap.server_time) {
        scratch.last_snapshot_time = Some(snap.server_time);
        scratch.next.clear();
        let registry = client_defs
            .as_deref()
            .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
        for es in &snap.entities {
            if es.e_type != ET_VEHICLE || !decode_entity_vehicle_horn(es) {
                continue;
            }
            let Ok(entity_num) = u16::try_from(es.number) else {
                continue;
            };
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
            scratch.next.insert(
                entity_num,
                ActiveHorn {
                    path: path.to_owned(),
                    pos: et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, HORN_HEIGHT)),
                },
            );
        }
        let stopped = diff_stopped_horns(&mut scratch.active, &mut scratch.next);
        if let Some(sounds) = sound_writer.as_deref_mut() {
            for (entity_num, path) in stopped {
                sounds.write(PlaySoundEvent::LoopingEntity {
                    entity_num,
                    path,
                    pos: Vec3::ZERO,
                    volume: 0.0,
                    range: 0.0,
                    active: false,
                });
            }
        }
    }

    // Refresh active horns every frame so `LoopingEntitySounds::prune_stale` keeps them alive
    // between 20 Hz snapshots while the flag stays up.
    if scratch.active.is_empty() {
        return;
    }
    let Some(sounds) = sound_writer.as_deref_mut() else {
        return;
    };
    for (&entity_num, horn) in &scratch.active {
        sounds.write(PlaySoundEvent::LoopingEntity {
            entity_num,
            path: horn.path.clone(),
            pos: horn.pos,
            volume: 1.0,
            range: VEHICLE_HORN_RANGE,
            active: true,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> ActiveHorn {
        ActiveHorn {
            path: path.to_owned(),
            pos: Vec3::ZERO,
        }
    }

    #[test]
    fn stopped_horns_are_reported_when_flag_drops_or_vehicle_leaves_snapshot() {
        let mut active = HashMap::new();
        let mut next = HashMap::new();

        // Vehicle 600 starts honking.
        next.insert(600, entry("sound/etgold/vehicles/truck_horn.wav"));
        assert!(diff_stopped_horns(&mut active, &mut next).is_empty());
        assert!(active.contains_key(&600));

        // Still honking across snapshots: not stopped.
        next.insert(600, entry("sound/etgold/vehicles/truck_horn.wav"));
        next.insert(601, entry("sound/etgold/vehicles/truck_horn.wav"));
        assert!(diff_stopped_horns(&mut active, &mut next).is_empty());
        assert_eq!(active.len(), 2);

        // Vehicle 600 stops honking; 601 keeps honking.
        next.insert(601, entry("sound/etgold/vehicles/truck_horn.wav"));
        let stopped = diff_stopped_horns(&mut active, &mut next);
        assert_eq!(
            stopped,
            vec![(600, "sound/etgold/vehicles/truck_horn.wav".to_owned())]
        );
        assert!(!active.contains_key(&600));
        assert!(active.contains_key(&601));

        // Vehicle 601 leaves snapshot.
        let stopped = diff_stopped_horns(&mut active, &mut next);
        assert_eq!(
            stopped,
            vec![(601, "sound/etgold/vehicles/truck_horn.wav".to_owned())]
        );
        assert!(active.is_empty());
    }
}
