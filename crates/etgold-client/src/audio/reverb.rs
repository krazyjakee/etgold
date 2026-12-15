//! Cheap environmental reverb: caves, bunkers and halls ring, open ground stays dry.
//!
//! - One shared [`FreeverbNode`] ([`ReverbBusNode`]) fed by a per-voice [`SendNode`] on combat,
//!   vehicle one-shot, and proximity-voice pools, damped through a lowpass before returning
//!   to the effects bus. Map `.sps` ambient loops and distant baked-echo layers stay dry.
//! - Sustained vehicle tones get short stereo reflections with no recirculating delay.
//! - "How enclosed" a point is comes from a handful of BSP ray probes (sky / unobstructed rays
//!   count as open), cached on a coarse grid so repeat sounds from the same area cost a lookup.
//! - Each voice's send level follows the enclosure **at the sound** (a shot inside a bunker rings
//!   even when heard from outside); the reverb's room size follows the enclosure **at the
//!   listener**, smoothed so doorways blend instead of snapping.
//!
//! Works on every map with no per-map data: it only reads the loaded collision model.
//!
//! Music and UI/menu sounds stay dry (positional ones are tagged [`NoReverb`]); global cues
//! (announcer, HQ, hit beeps) keep a silent send. The listener's own head-locked sounds
//! (footsteps, gunfire) are tagged [`ListenerReverb`] and ring in the listener's surroundings.
//!
//! The reverb is muted during intermission (the end-of-round view is a fixed camera over the
//! debriefing and its music), and its tail is flushed whenever the listener teleports (spawn,
//! intermission camera) or the reverb resumes, so a tail from one place never keeps ringing,
//! re-tuned to another room's size, somewhere else.

mod vehicle;

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_seedling::firewheel::dsp::distance_attenuation::DistanceAttenuation;
use bevy_seedling::firewheel::dsp::volume::{DEFAULT_MIN_AMP, amp_to_linear_volume_clamped};
use bevy_seedling::prelude::{
    EffectOf, NodeLabel, SampleEffects, SendNode, SpatialBasicNode, SpatialListener3D,
    Volume as SeedlingVolume,
};
use etgold_cgame::GameStateKind;
use etgold_cgame::bg_public::PM_INTERMISSION;
use etgold_physics::{ClipMap, MASK_SOLID, SURF_SKY};
use firewheel::nodes::freeverb::FreeverbNode;

use crate::audio::buses::UnderwaterLowpassNode;
use crate::bridge::ClientGameSession;
use crate::render::coords::bevy_to_et_pos;
use crate::render::multiview::MultiviewCamera;
use crate::render::{MapCollision, SkyPortalCamera};
use crate::ui::CvarStore;

pub use vehicle::VehicleReflectionsNode;
pub(super) use vehicle::vehicle_loop_send;

/// Marks a sample player that must stay dry (music and UI/menu sounds, even when positional).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct NoReverb;

/// Marks a head-locked (non-spatial) player of the listener's own entity — footsteps, own
/// gunfire, reloads — whose send follows the listener's surroundings.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct ListenerReverb;

/// Firewheel node label of the shared environmental reverb.
#[derive(NodeLabel, Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReverbBusNode;

/// Cvar scaling every reverb send (`0` disables the reverb entirely).
pub const REVERB_CVAR: &str = "s_reverb";

/// Enclosure cache cell edge (world units).
pub const CELL_SIZE: f32 = 128.0;
/// Probe ray length (world units); anything farther counts as open.
pub const PROBE_RANGE: f32 = 2048.0;
/// Probes start this far above the sound origin (entity origins often sit on the floor).
const PROBE_LIFT: f32 = 24.0;
/// New source cells per update interval, shared by ongoing sounds and newly started ones.
const MAX_PROBES_PER_INTERVAL: usize = 6;
/// The cache is dropped wholesale past this many cells (a few hundred KB at most).
const MAX_CACHED_CELLS: usize = 16_384;
/// Send gain of a fully enclosed, full-volume, point-blank source.
///
/// Firewheel's Freeverb applies `SCALE_WET = 3.0` on top of eight parallel combs and four
/// non-unitary Jezard allpasses (~2x broadband RMS gain), so keeping the send around `0.14`
/// yields a natural wet/dry balance (~-15 dB RMS) without saturating or howling when multiple
/// spatial voices play together.
const REVERB_SEND_MAX: f32 = 0.14;
/// Maximum `FreeverbNode::room_size` for large enclosed caves/halls.
///
/// Firewheel's Freeverb maps `room_size` to comb feedback `0.70 + 0.28 * room_size`; above
/// `~0.75` with light damping, its comb resonances spike past +25 dB in the 1.3–4.2 kHz band and
/// ring like microphone feedback.
const REVERB_ROOM_MAX: f32 = 0.72;
/// Minimum `FreeverbNode::damping` in enclosed spaces (higher = stronger comb HF damping;
/// Firewheel scales `damping` by `0.4`, so low values leave upper-mid comb harmonics undamped).
const REVERB_DAMPING_ENCLOSED: f32 = 0.60;
/// `FreeverbNode::damping` in open air (darker, faster-decaying tail).
const REVERB_DAMPING_OPEN: f32 = 0.85;
/// Post-reverb 2-pole Butterworth lowpass cutoff (Hz) taming Freeverb's metallic upper-mid comb
/// ringing before returning into the effects bus.
const REVERB_OUTPUT_LOWPASS_HZ: f32 = 2_800.0;
/// Time constant (seconds) of the listener room-size / damping blend.
const ROOM_SMOOTH_SECONDS: f32 = 0.4;
/// Listener moves farther than this (world units) in one frame count as a teleport: the room
/// snaps and the old tail is flushed instead of blending.
const TELEPORT_DISTANCE: f32 = 512.0;

const D: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Z-up probe directions and their weight in the openness estimate. Rays toward the sky weigh
/// more: open sky overhead is the strongest "outdoors" cue. No downward ray (always floor).
const PROBE_DIRS: [([f32; 3], f32); 13] = [
    ([1.0, 0.0, 0.0], 1.0),
    ([D, D, 0.0], 1.0),
    ([0.0, 1.0, 0.0], 1.0),
    ([-D, D, 0.0], 1.0),
    ([-1.0, 0.0, 0.0], 1.0),
    ([-D, -D, 0.0], 1.0),
    ([0.0, -1.0, 0.0], 1.0),
    ([D, -D, 0.0], 1.0),
    ([D, 0.0, D], 1.5),
    ([0.0, D, D], 1.5),
    ([-D, 0.0, D], 1.5),
    ([0.0, -D, D], 1.5),
    ([0.0, 0.0, 1.0], 4.0),
];

/// How enclosed a point is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Enclosure {
    /// `0` = open sky all around, `1` = every probe hit a wall or ceiling.
    pub enclosed: f32,
    /// Mean distance (world units) to the walls the probes hit (`PROBE_RANGE` if none).
    pub mean_distance: f32,
}

impl Enclosure {
    /// Fully open (no reverb).
    pub const OPEN: Self = Self {
        enclosed: 0.0,
        mean_distance: PROBE_RANGE,
    };
}

/// Folds probe results (`weight`, `Some(distance)` if a wall was hit, `None` if open) into an
/// [`Enclosure`]. `None` when no probe produced a result.
#[must_use]
pub fn enclosure_from_hits(hits: &[(f32, Option<f32>)]) -> Option<Enclosure> {
    let total: f32 = hits.iter().map(|(w, _)| w).sum();
    if total.is_nan() || total <= 0.0 {
        return None;
    }
    let (mut closed, mut dist_sum, mut dist_count) = (0.0f32, 0.0f32, 0u32);
    for &(w, d) in hits {
        if let Some(d) = d {
            closed += w;
            dist_sum += d;
            dist_count += 1;
        }
    }
    let mean_distance = if dist_count == 0 {
        PROBE_RANGE
    } else {
        dist_sum / dist_count as f32
    };
    Some(Enclosure {
        enclosed: (closed / total).clamp(0.0, 1.0),
        mean_distance: mean_distance.clamp(0.0, PROBE_RANGE),
    })
}

/// Fires the [`PROBE_DIRS`] rays from just above `origin` (ET Z-up) against worldspawn.
/// `None` if the origin is buried in solid geometry.
#[must_use]
pub fn probe_enclosure(clip: &ClipMap, origin: glam::Vec3) -> Option<Enclosure> {
    if !origin.is_finite() {
        return None;
    }
    let lifted = origin + glam::Vec3::Z * PROBE_LIFT;
    let start = if clip.point_contents(lifted, 0) & MASK_SOLID == 0 {
        lifted
    } else if clip.point_contents(origin, 0) & MASK_SOLID == 0 {
        origin
    } else {
        return None;
    };
    let mut hits = [(0.0f32, None::<f32>); PROBE_DIRS.len()];
    let mut n = 0;
    for (dir, weight) in PROBE_DIRS {
        let end = start + glam::Vec3::from_array(dir) * PROBE_RANGE;
        let tr = clip.box_trace(
            start,
            end,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        if tr.start_solid || tr.all_solid || !tr.fraction.is_finite() {
            continue;
        }
        let open = tr.fraction >= 1.0 || tr.surface_flags & SURF_SKY != 0;
        hits[n] = (weight, (!open).then_some(tr.fraction * PROBE_RANGE));
        n += 1;
    }
    enclosure_from_hits(&hits[..n])
}

/// Freeverb `(room_size, damping)` for the listener's surroundings: tight rooms get short tails,
/// caves and halls long ones; open ground collapses to a short, dark tail.
#[must_use]
pub fn reverb_room(enc: Enclosure) -> (f32, f32) {
    const NEAR: f32 = 64.0;
    const FAR: f32 = 1536.0;
    let d = enc.mean_distance.clamp(NEAR, FAR);
    let t = (d / NEAR).ln() / (FAR / NEAR).ln();
    let enclosed = enc.enclosed.clamp(0.0, 1.0);
    let room = 0.25 + (0.35 + (REVERB_ROOM_MAX - 0.35) * t - 0.25) * enclosed;
    let damping = REVERB_DAMPING_ENCLOSED
        + (REVERB_DAMPING_OPEN - REVERB_DAMPING_ENCLOSED) * (1.0 - enclosed);
    (
        room.clamp(0.0, REVERB_ROOM_MAX),
        damping.clamp(REVERB_DAMPING_ENCLOSED, 1.0),
    )
}

/// Raw amplitude gain of a voice's reverb send. The reverb falls off slower than the direct sound
/// (`sqrt` of the ET distance gain), so distant shots in enclosed spaces read as mostly tail.
#[must_use]
pub fn reverb_send_gain(source_enclosed: f32, distance_gain: f32, volume: f32, amount: f32) -> f32 {
    let g = REVERB_SEND_MAX
        * source_enclosed.clamp(0.0, 1.0).powf(1.5)
        * distance_gain.clamp(0.0, 1.0).sqrt()
        * volume.clamp(0.0, 1.0)
        * amount.clamp(0.0, 2.0);
    if g.is_finite() { g } else { 0.0 }
}

/// Distance gain at or below which a spatial voice is inaudible and skips reverb raycasts.
const REVERB_AUDIBILITY_THRESHOLD: f32 = 1e-4;

/// `DistanceModel::Linear` gain of a spatial node (ET's `S_SpatializeOrigin` falloff).
fn linear_distance_gain(distance: f32, att: &DistanceAttenuation) -> f32 {
    if !distance.is_finite() {
        return 0.0;
    }
    let span = att.max_distance - att.reference_distance;
    if distance <= att.reference_distance || span <= 0.0 {
        return 1.0;
    }
    (1.0 - (distance - att.reference_distance) / span).clamp(0.0, 1.0)
}

fn cell_of(p: glam::Vec3) -> IVec3 {
    let c = (p / CELL_SIZE).floor();
    IVec3::new(c.x as i32, c.y as i32, c.z as i32)
}

/// Grid of probed [`Enclosure`]s for the loaded map (`None` = origin was in solid).
#[derive(Resource, Default)]
pub struct EnclosureCache {
    clip_id: usize,
    cells: HashMap<IVec3, Option<Enclosure>>,
}

impl EnclosureCache {
    fn sync_map(&mut self, clip: &Arc<ClipMap>) {
        let id = Arc::as_ptr(clip) as usize;
        if self.clip_id != id || self.cells.len() > MAX_CACHED_CELLS {
            self.clip_id = id;
            self.cells.clear();
        }
    }

    /// Cached enclosure at `p`, probing if `budget` allows (`None` once the budget is spent).
    fn lookup(
        &mut self,
        clip: &ClipMap,
        p: glam::Vec3,
        budget: &mut usize,
    ) -> Option<Option<Enclosure>> {
        let cell = cell_of(p);
        if let Some(hit) = self.cells.get(&cell) {
            return Some(*hit);
        }
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let enc = probe_enclosure(clip, p);
        self.cells.insert(cell, enc);
        Some(enc)
    }

    /// Cached enclosure (`0.0` = open sky, `1.0` = fully enclosed) at `listener_et` (ET Z-up),
    /// probing at most one cell on cache miss. Returns `0.0` if `listener_et` is buried or
    /// non-finite.
    pub(crate) fn listener_enclosed(
        &mut self,
        clip: &Arc<ClipMap>,
        listener_et: glam::Vec3,
    ) -> f32 {
        if !listener_et.is_finite() {
            return 0.0;
        }
        self.sync_map(clip);
        let mut budget = 1;
        match self.lookup(clip, listener_et, &mut budget) {
            Some(Some(enc)) => enc.enclosed,
            _ => 0.0,
        }
    }
}

/// Smoothed listener-side reverb state.
#[derive(Resource)]
pub struct ReverbState {
    listener: Enclosure,
    room_size: f32,
    damping: f32,
    /// Listener position (Bevy space) at the last room update, or `None` while inactive.
    last_listener_pos: Option<Vec3>,
}

impl Default for ReverbState {
    fn default() -> Self {
        let (room_size, damping) = reverb_room(Enclosure::OPEN);
        Self {
            listener: Enclosure::OPEN,
            room_size,
            damping,
            last_listener_pos: None,
        }
    }
}

/// Whether the listener jumped from `prev` to `now` (teleport, spawn, intermission camera).
#[must_use]
pub fn listener_teleported(prev: Option<Vec3>, now: Vec3) -> bool {
    prev.is_some_and(|p| {
        let d = p.distance(now);
        !d.is_finite() || d > TELEPORT_DISTANCE
    })
}

/// End-of-round intermission (`GS_INTERMISSION` or a `PM_INTERMISSION` snapshot).
fn in_intermission(session: &ClientGameSession) -> bool {
    session.is_connected()
        && (session.cgame.state.match_info.game_state == GameStateKind::Intermission
            || session
                .cgame
                .interpolator
                .snap()
                .is_some_and(|s| s.player_state.pm_type == PM_INTERMISSION))
}

/// Spawns the shared reverb and its post-reverb damping lowpass, returning into `output` (the
/// effects bus).
pub fn spawn_reverb_bus(commands: &mut Commands, output: impl NodeLabel + Clone) {
    use bevy_seedling::prelude::Connect;
    commands
        .spawn((
            vehicle::VehicleReflectionsBus,
            VehicleReflectionsNode::default(),
        ))
        .chain_node(UnderwaterLowpassNode {
            cutoff_hz: REVERB_OUTPUT_LOWPASS_HZ,
        })
        .connect(output.clone());

    let (room_size, damping) = reverb_room(Enclosure::OPEN);
    commands
        .spawn((
            ReverbBusNode,
            FreeverbNode {
                room_size,
                damping,
                width: 1.0,
                ..FreeverbNode::default()
            },
        ))
        .chain_node(UnderwaterLowpassNode {
            cutoff_hz: REVERB_OUTPUT_LOWPASS_HZ,
        })
        .connect(output);
}

/// Default (silent) send for spatial sampler pools.
#[must_use]
pub fn reverb_send() -> SendNode {
    SendNode::new(SeedlingVolume::SILENT, ReverbBusNode)
}

/// Minimum interval between room and ongoing voice updates (~15 Hz).
const REVERB_UPDATE_INTERVAL_SECS: f32 = 1.0 / 15.0;

/// Refresh the room and ongoing voices at 15 Hz, but set new sends before playback starts.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_environmental_reverb(
    time: Res<Time>,
    collision: Option<Res<MapCollision>>,
    cvars: Option<Res<CvarStore>>,
    hw_profile: Option<Res<crate::hardware_profile::HardwareProfileState>>,
    session: Option<Res<ClientGameSession>>,
    mut cache: ResMut<EnclosureCache>,
    mut state: ResMut<ReverbState>,
    mut throttle_accum: Local<f32>,
    mut budget: Local<usize>,
    listeners: Query<
        &GlobalTransform,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut reverb: Query<&mut FreeverbNode, With<ReverbBusNode>>,
    mut reflections: Query<&mut VehicleReflectionsNode>,
    mut sends: Query<(&mut SendNode, &EffectOf)>,
    players: Query<(
        Option<&GlobalTransform>,
        &SampleEffects,
        Has<NoReverb>,
        Has<ListenerReverb>,
    )>,
    spatial: Query<&SpatialBasicNode>,
) {
    let low_end = hw_profile.as_deref().is_some_and(|hp| {
        matches!(
            hp.recommendation.tier,
            crate::hardware_profile::HardwareTier::Low
                | crate::hardware_profile::HardwareTier::Software
        )
    });
    let amount = cvars
        .as_ref()
        .and_then(|c| c.0.get_f32(REVERB_CVAR))
        .filter(|v| v.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 2.0);
    let clip = collision.as_ref().and_then(|c| c.clip.as_ref());
    let listener_pos = listeners.iter().next().map(GlobalTransform::translation);

    let enabled = amount > 0.0 && !session.as_deref().is_some_and(in_intermission);
    let (Some(clip), Some(listener_pos), true) = (clip, listener_pos, enabled) else {
        if state.last_listener_pos.is_none() {
            return;
        }
        state.last_listener_pos = None;
        *throttle_accum = 0.0;
        for mut node in &mut reverb {
            node.pause = true;
        }
        for mut node in &mut reflections {
            node.paused = true;
        }
        for (mut send, _) in &mut sends {
            if send.send_volume != SeedlingVolume::SILENT {
                send.send_volume = SeedlingVolume::SILENT;
            }
        }
        return;
    };
    let teleported = listener_teleported(state.last_listener_pos, listener_pos);
    *throttle_accum += time.delta_secs();
    let refresh = state.last_listener_pos.is_none()
        || teleported
        || *throttle_accum >= REVERB_UPDATE_INTERVAL_SECS;
    if refresh {
        let elapsed_dt = std::mem::take(&mut *throttle_accum);
        cache.sync_map(clip);
        state.last_listener_pos = Some(listener_pos);
        // Lower tiers still hear the room. Limit extra source probes and fall back to the
        // listener's enclosure on cache misses once the interval's budget is spent.
        *budget = if low_end { 1 } else { MAX_PROBES_PER_INTERVAL };
        let mut listener_budget = 1;
        let pos = bevy_to_et_pos(listener_pos);
        if let Some(Some(enc)) = cache.lookup(clip, pos, &mut listener_budget) {
            state.listener = enc;
        }
        let (room_target, damping_target) = reverb_room(state.listener);
        let k = if teleported {
            1.0
        } else {
            1.0 - (-elapsed_dt / ROOM_SMOOTH_SECONDS).exp()
        };
        state.room_size += (room_target - state.room_size) * k;
        state.damping += (damping_target - state.damping) * k;
        for mut node in &mut reflections {
            if node.paused || teleported {
                node.paused = false;
                node.reset.notify();
            }
        }
        for mut node in &mut reverb {
            if node.pause || teleported {
                // Pausing retains the delay buffers. Flush the old tail on resume or teleport.
                node.pause = false;
                node.reset.notify();
            }
            if (node.room_size - state.room_size).abs() > 1e-3 {
                node.room_size = state.room_size;
            }
            if (node.damping - state.damping).abs() > 1e-3 {
                node.damping = state.damping;
            }
        }
    }

    for (mut send, effect_of) in &mut sends {
        // Seedling adds a silent send when it assigns a voice. Waiting until the next room
        // update would lose the attack of short sounds such as footsteps.
        if !refresh && !send.is_added() {
            continue;
        }
        let Ok((transform, effects, dry, at_listener)) = players.get(effect_of.0) else {
            // Pool templates: not a player.
            continue;
        };
        let gain = if dry {
            0.0
        } else if at_listener {
            // Player volume is applied by the sampler ahead of the send.
            reverb_send_gain(state.listener.enclosed, 1.0, 1.0, amount)
        } else if let Some(transform) = transform
            && let Some(node) = effects.iter().find_map(|e| spatial.get(e).ok())
        {
            let pos = transform.translation();
            let distance_gain =
                linear_distance_gain(pos.distance(listener_pos), &node.distance_attenuation);
            if distance_gain > REVERB_AUDIBILITY_THRESHOLD {
                let enclosed = match cache.lookup(clip, bevy_to_et_pos(pos), &mut budget) {
                    Some(Some(enc)) => enc.enclosed,
                    Some(None) | None => state.listener.enclosed,
                };
                reverb_send_gain(enclosed, distance_gain, node.volume.amp(), amount)
            } else {
                0.0
            }
        } else {
            // Global cues and pool templates keep the default silent send.
            continue;
        };
        // Firewheel squares Volume::Linear slider values to obtain the actual amplitude.
        let volume = SeedlingVolume::Linear(amp_to_linear_volume_clamped(gain, DEFAULT_MIN_AMP));
        if send.send_volume != volume {
            send.send_volume = volume;
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy_seedling::sample_effects;

    use super::*;
    use crate::audio::channels::et_spatial_node;

    #[test]
    fn probe_dirs_are_unit_and_never_point_down() {
        for (d, w) in PROBE_DIRS {
            let v = glam::Vec3::from_array(d);
            assert!((v.length() - 1.0).abs() < 1e-4, "{d:?}");
            assert!(v.z >= 0.0);
            assert!(w > 0.0);
        }
    }

    #[test]
    fn enclosure_weighs_open_and_closed_rays() {
        let all_closed = [(1.0, Some(100.0)), (4.0, Some(300.0))];
        let enc = enclosure_from_hits(&all_closed).unwrap();
        assert_eq!(enc.enclosed, 1.0);
        assert!((enc.mean_distance - 200.0).abs() < 1e-3);

        let sky_above = [(1.0, Some(100.0)), (4.0, None)];
        let enc = enclosure_from_hits(&sky_above).unwrap();
        assert!((enc.enclosed - 0.2).abs() < 1e-6);

        let open = enclosure_from_hits(&[(1.0, None), (4.0, None)]).unwrap();
        assert_eq!(open.enclosed, 0.0);
        assert_eq!(open.mean_distance, PROBE_RANGE);
        assert!(enclosure_from_hits(&[]).is_none());
    }

    #[test]
    fn caves_ring_longer_than_closets_and_open_ground() {
        let closet = reverb_room(Enclosure {
            enclosed: 1.0,
            mean_distance: 64.0,
        });
        let cave = reverb_room(Enclosure {
            enclosed: 1.0,
            mean_distance: 900.0,
        });
        let open = reverb_room(Enclosure::OPEN);
        assert!(cave.0 > closet.0);
        assert!(closet.0 >= open.0);
        assert!(open.1 > cave.1, "open air tail is darker");
        for (r, d) in [closet, cave, open] {
            assert!(
                (0.0..=REVERB_ROOM_MAX).contains(&r)
                    && (REVERB_DAMPING_ENCLOSED..=1.0).contains(&d)
            );
        }
    }

    #[test]
    fn send_gain_follows_source_enclosure_and_distance() {
        assert_eq!(reverb_send_gain(0.0, 1.0, 1.0, 1.0), 0.0);
        assert_eq!(reverb_send_gain(1.0, 1.0, 1.0, 0.0), 0.0);
        let near = reverb_send_gain(1.0, 1.0, 1.0, 1.0);
        let far = reverb_send_gain(1.0, 0.25, 1.0, 1.0);
        assert!((near - REVERB_SEND_MAX).abs() < 1e-6);
        assert!(
            (far - REVERB_SEND_MAX * 0.5).abs() < 1e-6,
            "tail decays slower than direct"
        );
        assert!(reverb_send_gain(0.5, 1.0, 1.0, 1.0) < near);
        assert_eq!(reverb_send_gain(f32::NAN, 1.0, 1.0, 1.0), 0.0);
    }

    #[test]
    fn teleports_are_large_single_frame_jumps() {
        let a = Vec3::new(10.0, 0.0, 10.0);
        assert!(
            !listener_teleported(None, a),
            "first frame is not a teleport"
        );
        assert!(!listener_teleported(Some(a), a + Vec3::X * 40.0), "running");
        assert!(
            listener_teleported(Some(a), a + Vec3::Z * 2000.0),
            "spawn / intermission"
        );
        assert!(listener_teleported(Some(a), Vec3::NAN));
    }

    #[test]
    fn cells_are_floor_quantized() {
        assert_eq!(
            cell_of(glam::Vec3::new(0.0, 127.9, -0.1)),
            IVec3::new(0, 0, -1)
        );
        assert_eq!(
            cell_of(glam::Vec3::new(128.0, -128.0, 0.0)),
            IVec3::new(1, -1, 0)
        );
    }

    fn reverb_app() -> App {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<EnclosureCache>()
            .init_resource::<ReverbState>()
            .insert_resource(MapCollision {
                clip: Some(Arc::new(ClipMap::empty())),
            })
            .add_systems(Update, update_environmental_reverb);

        // Listener at origin.
        app.world_mut().spawn((
            SpatialListener3D,
            GlobalTransform::from_translation(Vec3::ZERO),
        ));
        app
    }

    fn send_amplitude(app: &App, player: Entity) -> f32 {
        app.world()
            .get::<SampleEffects>(player)
            .unwrap()
            .iter()
            .find_map(|e| app.world().get::<SendNode>(e))
            .unwrap()
            .send_volume
            .amp()
    }

    #[test]
    fn cave_sends_reach_their_intended_amplitude_on_the_first_frame() {
        use crate::hardware_profile::{HardwareProfileState, HardwareTier};

        let mut app = reverb_app();
        let mut profile = HardwareProfileState::default();
        profile.recommendation.tier = HardwareTier::Low;
        let mut cvars = etgold_cvar::CvarRegistry::new();
        crate::audio::settings::register_audio_cvars(&mut cvars);
        app.insert_resource(profile)
            .insert_resource(CvarStore(cvars));

        // Seed the listener's cell and let the room update before any samples start.
        let clip = app.world().resource::<MapCollision>().clip.clone().unwrap();
        let mut cache = app.world_mut().resource_mut::<EnclosureCache>();
        cache.sync_map(&clip);
        cache.cells.insert(
            IVec3::ZERO,
            Some(Enclosure {
                enclosed: 1.0,
                mean_distance: 900.0,
            }),
        );
        app.update();

        let local = app
            .world_mut()
            .spawn((ListenerReverb, sample_effects![reverb_send()]))
            .id();
        let node = et_spatial_node(1000.0, 0.5);
        let source_amp = node.volume.amp();
        let nearby = app
            .world_mut()
            .spawn((
                GlobalTransform::IDENTITY,
                sample_effects![reverb_send(), node],
            ))
            .id();
        let outside = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(Vec3::X * 256.0),
                sample_effects![reverb_send(), et_spatial_node(1000.0, 1.0)],
            ))
            .id();

        // No time elapsed since the last room update. Check what the DSP receives.
        app.update();
        assert!((send_amplitude(&app, local) - REVERB_SEND_MAX).abs() < 1e-6);
        assert!((send_amplitude(&app, nearby) - REVERB_SEND_MAX * source_amp).abs() < 1e-6);
        assert_eq!(send_amplitude(&app, outside), 0.0);

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_f32(REVERB_CVAR, 0.0)
            .unwrap();
        app.update();
        assert_eq!(send_amplitude(&app, local), 0.0);
        assert_eq!(send_amplitude(&app, nearby), 0.0);
    }

    #[test]
    fn vehicle_loops_reflect_near_surfaces_and_obey_the_reverb_switch() {
        use crate::audio::channels::et_vehicle_spatial_node;

        let mut app = reverb_app();
        let mut cvars = etgold_cvar::CvarRegistry::new();
        crate::audio::settings::register_audio_cvars(&mut cvars);
        app.insert_resource(CvarStore(cvars));
        let bus = app
            .world_mut()
            .spawn(VehicleReflectionsNode::default())
            .id();
        let clip = app.world().resource::<MapCollision>().clip.clone().unwrap();
        let mut cache = app.world_mut().resource_mut::<EnclosureCache>();
        cache.sync_map(&clip);
        cache.cells.insert(
            IVec3::X,
            Some(Enclosure {
                enclosed: 0.35,
                mean_distance: 80.0,
            }),
        );
        let engine = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(Vec3::X * CELL_SIZE),
                sample_effects![
                    vehicle_loop_send(),
                    et_vehicle_spatial_node(1000.0, 1.0, 0.25, 8000.0, true)
                ],
            ))
            .id();
        app.update();
        let expected = reverb_send_gain(0.35, 1.0, 1.0, 1.0);
        assert!(expected > 0.0);
        assert!((send_amplitude(&app, engine) - expected).abs() < 1e-6);
        for amount in [0.0, 1.0] {
            app.world_mut()
                .resource_mut::<CvarStore>()
                .0
                .set_f32(REVERB_CVAR, amount)
                .unwrap();
            app.update();
            let node = app.world().get::<VehicleReflectionsNode>(bus).unwrap();
            assert_eq!(node.paused, amount == 0.0);
            assert!((send_amplitude(&app, engine) - expected * amount).abs() < 1e-6);
        }
    }

    #[test]
    fn reverb_skips_enclosure_raycasts_for_inaudible_emitters() {
        let mut app = reverb_app();

        // Far emitter well outside its 1000-unit range (`distance_gain == 0.0`) with a non-silent
        // stale send that must be silenced without probing its cell.
        let far_pos = Vec3::new(5000.0, 0.0, 0.0);
        let far_player = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(far_pos),
                sample_effects![
                    SendNode::new(SeedlingVolume::Linear(0.2), ReverbBusNode),
                    et_spatial_node(1000.0, 1.0),
                ],
            ))
            .id();

        // Near emitter well inside its 1000-unit range (`distance_gain > 1e-4`) must be probed.
        let near_pos = Vec3::new(256.0, 0.0, 0.0);
        app.world_mut().spawn((
            GlobalTransform::from_translation(near_pos),
            sample_effects![reverb_send(), et_spatial_node(1000.0, 1.0)],
        ));

        app.update();

        let cache = app.world().resource::<EnclosureCache>();
        assert!(
            !cache.cells.contains_key(&cell_of(bevy_to_et_pos(far_pos))),
            "inaudible far emitter must not trigger enclosure raycast probes"
        );
        assert!(
            cache.cells.contains_key(&cell_of(bevy_to_et_pos(near_pos))),
            "audible near emitter must probe its enclosure cell"
        );

        assert_eq!(
            send_amplitude(&app, far_player),
            0.0,
            "inaudible emitter's stale reverb send must be silenced"
        );
    }
}
