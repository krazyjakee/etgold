//! Pure far-field audio model: which far noise cues to play, distance gain, air-absorption
//! lowpass, speed-of-sound delay, stock `*_far.wav` sample choice and burst spacing.

use etgold_net::far_noise::{FarNoise, FarNoiseKind};

use crate::audio::channels::NO_MUFFLE_CUTOFF_HZ;

/// Speed of sound in Quake units per second (1 unit ~ 1 inch: 343 m/s ~ 13,500 in/s).
pub const SPEED_OF_SOUND_UPS: f32 = 13_500.0;
/// Longest propagation delay applied to a far sound (seconds).
pub const MAX_PROPAGATION_DELAY_SECS: f32 = 1.6;

/// Stock `CG_FireWeapon` plays `flashEchoSound` for shooters up to this far away (and the fire
/// sound itself closer in), so a shooter in the snapshot is already covered inside it.
pub const STOCK_ECHO_MAX_DISTANCE: f32 = 4_096.0;
/// Stock `CG_MissileHitWall` plays the `*_far` explosion clip up to this far away. Explosion
/// temp events skip enemy LOS culling, so nearer blasts already reach the client.
pub const STOCK_EXPLOSION_FAR_MAX_DISTANCE: f32 = 8_000.0;
/// Audible range of the snapshot-driven tank cannon shot (`render/vehicles/fx.rs`).
pub const SNAPSHOT_CANNON_RANGE: f32 = 3_200.0;
/// Audible range of a snapshot-driven vehicle top MG burst (`render/vehicles/fx.rs`).
pub const SNAPSHOT_VEHICLE_MG_RANGE: f32 = 2_200.0;

/// Far-field audible ranges (Quake units).
pub const FAR_GUNFIRE_RANGE: f32 = 16_000.0;
pub const FAR_EXPLOSION_RANGE: f32 = 26_000.0;
pub const FAR_CANNON_RANGE: f32 = 22_000.0;
pub const FAR_ENGINE_RANGE: f32 = 10_000.0;

/// Distance at and inside which a far layer plays at its full level.
const GUNFIRE_REFERENCE: f32 = 3_000.0;
const EXPLOSION_REFERENCE: f32 = 6_000.0;
const CANNON_REFERENCE: f32 = 4_000.0;
const ENGINE_REFERENCE: f32 = 1_500.0;
/// Distance-law exponent: `1.0` is free-field inverse distance (-6 dB per doubling); a little
/// gentler keeps a big battle audible across the map.
const FAR_ROLLOFF_EXPONENT: f32 = 0.8;
/// The last `1 - FAR_TAPER_START` of each range fades smoothly to silence.
const FAR_TAPER_START: f32 = 0.6;

/// Lowpass cutoff of a far sound just outside its reference distance, and at full range.
const FAR_CUTOFF_NEAR_HZ: f32 = 5_200.0;
const FAR_CUTOFF_FAR_HZ: f32 = 420.0;
/// Extra muffling of a source the snapshot hides from us (behind terrain or walls).
pub const OCCLUDED_CUTOFF_HZ: f32 = 1_600.0;

/// Near engine loops (`vehicle_engine`) fall silent at about this distance; the far engine layer
/// fades in across `ENGINE_HANDOVER_START..ENGINE_HANDOVER_END` for vehicles the near system
/// already plays.
pub const ENGINE_HANDOVER_START: f32 = 1_000.0;
pub const ENGINE_HANDOVER_END: f32 = 1_970.0;
/// Level of the far engine layer relative to the near loop.
const FAR_ENGINE_LEVEL: f32 = 0.6;

/// Most shots of one burst cue that are actually played (spread over the server window).
pub const MAX_SHOTS_PER_CUE: u8 = 5;
/// Server gunfire aggregation window (`etgold-server` `vehicles/far_noise.rs`).
pub const GUNFIRE_WINDOW_SECS: f32 = 0.4;

/// What the snapshot already tells us about a cue's source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceView {
    /// Aggregated cue, or the source is not in our snapshot (culled or out of range).
    Hidden,
    /// The source is a player in our snapshot.
    Player,
    /// The source is a vehicle in our snapshot.
    Vehicle,
}

/// Smooth `0..1` step between `edge0` and `edge1`.
#[must_use]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Far-field distance gain: flat inside `reference`, then a gentle inverse-distance rolloff that
/// tapers to silence at `range`.
#[must_use]
pub fn far_distance_gain(distance: f32, reference: f32, range: f32) -> f32 {
    if !distance.is_finite() || distance >= range {
        return 0.0;
    }
    let reference = reference.max(1.0);
    let law = (reference / distance.max(reference)).powf(FAR_ROLLOFF_EXPONENT);
    let taper = 1.0 - smoothstep(range * FAR_TAPER_START, range, distance);
    (law * taper).clamp(0.0, 1.0)
}

/// Air-absorption lowpass cutoff (Hz) for a far sound: log-frequency slide from bright just
/// outside `reference` to a dull rumble at `range`; hidden sources are muffled further.
#[must_use]
pub fn far_cutoff_hz(distance: f32, reference: f32, range: f32, hidden: bool) -> f32 {
    let t = if distance.is_finite() && range > reference {
        ((distance - reference) / (range - reference)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let cutoff = FAR_CUTOFF_NEAR_HZ * (FAR_CUTOFF_FAR_HZ / FAR_CUTOFF_NEAR_HZ).powf(t);
    let cutoff = if hidden {
        cutoff.min(OCCLUDED_CUTOFF_HZ)
    } else {
        cutoff
    };
    cutoff.clamp(120.0, NO_MUFFLE_CUTOFF_HZ)
}

/// Seconds a sound takes to travel `distance` (capped).
#[must_use]
pub fn propagation_delay_secs(distance: f32) -> f32 {
    if !distance.is_finite() || distance <= 0.0 {
        return 0.0;
    }
    (distance / SPEED_OF_SOUND_UPS).min(MAX_PROPAGATION_DELAY_SECS)
}

/// `(reference, range)` of a one-shot cue kind.
#[must_use]
pub const fn oneshot_profile(kind: FarNoiseKind) -> (f32, f32) {
    match kind {
        FarNoiseKind::Gunfire => (GUNFIRE_REFERENCE, FAR_GUNFIRE_RANGE),
        FarNoiseKind::Explosion => (EXPLOSION_REFERENCE, FAR_EXPLOSION_RANGE),
        FarNoiseKind::Cannon => (CANNON_REFERENCE, FAR_CANNON_RANGE),
        FarNoiseKind::Engine => (ENGINE_REFERENCE, FAR_ENGINE_RANGE),
    }
}

/// `true` when the normal snapshot-driven sounds already cover a one-shot cue heard from
/// `distance`, so the far layer must stay quiet to avoid doubling it.
#[must_use]
pub fn covered_by_snapshot(kind: FarNoiseKind, distance: f32, source: SourceView) -> bool {
    match kind {
        FarNoiseKind::Gunfire => match source {
            SourceView::Player => distance < STOCK_ECHO_MAX_DISTANCE,
            SourceView::Vehicle => distance < SNAPSHOT_VEHICLE_MG_RANGE,
            SourceView::Hidden => false,
        },
        FarNoiseKind::Explosion => distance < STOCK_EXPLOSION_FAR_MAX_DISTANCE,
        FarNoiseKind::Cannon => {
            source != SourceView::Hidden && distance < SNAPSHOT_CANNON_RANGE * 0.9
        }
        // Engines crossfade instead (`far_engine_gain`).
        FarNoiseKind::Engine => false,
    }
}

/// Target gain of the far engine loop for a vehicle `distance` away with engine `load`
/// (`0..=15`). A vehicle in our snapshot fades the far layer in as its near loop fades out.
#[must_use]
pub fn far_engine_gain(distance: f32, load: u8, in_snapshot: bool) -> f32 {
    let handover = if in_snapshot {
        smoothstep(ENGINE_HANDOVER_START, ENGINE_HANDOVER_END, distance)
    } else {
        1.0
    };
    let load = f32::from(load.min(15)) / 15.0;
    far_distance_gain(distance, ENGINE_REFERENCE, FAR_ENGINE_RANGE)
        * handover
        * FAR_ENGINE_LEVEL
        * (0.55 + 0.45 * load)
}

/// Lowpass cutoff (Hz) of the far engine loop; `hidden` muffles a vehicle our snapshot omits.
#[must_use]
pub fn far_engine_cutoff_hz(distance: f32, hidden: bool) -> f32 {
    far_cutoff_hz(distance, ENGINE_REFERENCE, FAR_ENGINE_RANGE, hidden)
}

/// Playback speed of the far engine loop for engine `load` (`0..=15`).
#[must_use]
pub fn far_engine_speed(load: u8) -> f64 {
    0.86 + 0.24 * f64::from(load.min(15)) / 15.0
}

/// Base level of a one-shot cue kind (explosions and cannon are louder than small arms).
#[must_use]
pub const fn oneshot_level(kind: FarNoiseKind, intensity: u8) -> f32 {
    match kind {
        FarNoiseKind::Gunfire => 0.75,
        FarNoiseKind::Explosion if intensity > 0 => 1.0,
        FarNoiseKind::Explosion => 0.85,
        FarNoiseKind::Cannon => 1.0,
        FarNoiseKind::Engine => 0.0,
    }
}

/// Stock distant gunshot (`flashEchoSound`) for a weapon number, or `None` for weapons without
/// one (rocket launches: their impact is heard instead).
#[must_use]
pub const fn far_gunfire_sample(weapon: i32) -> Option<&'static str> {
    Some(match weapon {
        2 | 36 => "sound/weapons/luger/luger_far.wav",
        7 | 35 => "sound/weapons/colt/colt_far.wav",
        8 => "sound/weapons/thompson/thompson_far.wav",
        24 | 25 | 40 => "sound/weapons/garand/m1_far.wav",
        23 | 31 | 41 => "sound/weapons/k43/k43_far.wav",
        32 | 42 => "sound/weapons/fg42/fg42_far.wav",
        30 | 47 => "sound/weapons/mg42/mg42_far.wav",
        49 | 50 => "sound/weapons/browning/browning_far.wav",
        5 | 53 => return None,
        // MP40, MP34 and anything unknown.
        _ => "sound/weapons/mp40/mp40_far.wav",
    })
}

/// Stock distant explosion clip (`impactSound far`) for a weapon number.
#[must_use]
pub const fn far_explosion_sample(weapon: i32, large: bool) -> &'static str {
    match weapon {
        4 | 9 | 37 | 38 => "sound/weapons/grenade/gren_expl_far.wav",
        26 => "sound/weapons/landmine/mine_expl_far.wav",
        27 => "sound/weapons/satchel/satchel_expl_far.wav",
        15 => "sound/weapons/dynamite/dynamite_expl_far.wav",
        17 | 34 | 43 | 51 | 52 => "sound/weapons/mortar/mortar_expl_far.wav",
        13 => "sound/weapons/artillery/artillery_expl_far.wav",
        18 | 22 | 55 => "sound/weapons/airstrike/airstrike_expl_far.wav",
        5 | 53 => "sound/weapons/rocket/rocket_expl_far.wav",
        _ if large => "sound/weapons/artillery/artillery_expl_far.wav",
        _ => "sound/weapons/grenade/gren_expl_far.wav",
    }
}

/// Distant tank cannon report: the stock shot, heavily lowpassed by distance.
pub const FAR_CANNON_SAMPLE: &str = "sound/vehicles/tank/tank_fire.wav";

/// Sample for a one-shot cue, if any.
#[must_use]
pub fn oneshot_sample(cue: &FarNoise) -> Option<&'static str> {
    match cue.kind {
        FarNoiseKind::Gunfire => far_gunfire_sample(cue.weapon),
        FarNoiseKind::Explosion => Some(far_explosion_sample(cue.weapon, cue.intensity > 0)),
        FarNoiseKind::Cannon => Some(FAR_CANNON_SAMPLE),
        FarNoiseKind::Engine => None,
    }
}

/// Start offsets (seconds after the first shot) of the shots a gunfire cue stands for: the
/// first cue of a burst is one shot, later cues spread their count over the server window.
#[must_use]
pub fn burst_offsets(shots: u8) -> Vec<f32> {
    let n = shots.clamp(1, MAX_SHOTS_PER_CUE);
    let step = GUNFIRE_WINDOW_SECS / f32::from(n);
    (0..n).map(|i| f32::from(i) * step).collect()
}

/// Exponential approach of a far emitter toward a new (quantized, sparse) target position so
/// engine loops glide instead of jumping 256 units at each refresh.
#[must_use]
pub fn glide_toward(current: glam::Vec3, target: glam::Vec3, dt: f32, rate: f32) -> glam::Vec3 {
    if !current.is_finite() || current.distance_squared(target) > 4_000.0 * 4_000.0 {
        return target;
    }
    let k = 1.0 - (-rate.max(0.0) * dt.clamp(0.0, 0.25)).exp();
    current + (target - current) * k
}
