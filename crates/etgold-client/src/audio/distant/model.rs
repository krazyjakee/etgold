//! Pure far-field audio model: which far noise cues to play, distance gain, air-absorption
//! lowpass, speed-of-sound delay, stock `*_far.wav` sample choice and burst spacing.

use etgold_net::far_noise::{FarNoise, FarNoiseKind};
use etgold_physics::{ClipMap, MASK_SOLID, SURF_SKY};

use crate::audio::cache::normalize_sound_path_cow;
use crate::audio::channels::NO_MUFFLE_CUTOFF_HZ;
use crate::render::coords::smoothstep;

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

/// Listener enclosure below which the listener counts as outdoors / semi-open.
pub const OUTDOOR_ENCLOSURE_THRESHOLD: f32 = 0.65;
/// Air-absorption near cutoff (Hz) over unobstructed open line-of-sight.
pub const DIRECT_LOS_CUTOFF_NEAR_HZ: f32 = 7_500.0;
/// Maximum lowpass cutoff (Hz) for grazing / near-LOS paths (parapet, sandbag, ridge lip).
pub const NEAR_LOS_CUTOFF_MAX_HZ: f32 = 4_200.0;
/// Maximum lowpass cutoff (Hz) when blocked by terrain/walls while both ends are outdoors.
pub const OCCLUDED_OUTDOOR_CUTOFF_HZ: f32 = 1_250.0;
/// Maximum lowpass cutoff (Hz) when blocked behind heavy indoor/bunker walls.
pub const OCCLUDED_INDOOR_CUTOFF_HZ: f32 = 600.0;
/// Minimum linear gain worth queuing/spawning a distant voice for.
pub const DISTANT_MIN_AUDIBLE_GAIN: f32 = 0.01;

/// Reference and max carry distances (Quake units) for snapshot/event loud sounds over open LOS.
const DISTANT_GUNFIRE_REFERENCE: f32 = 1_350.0;
const DISTANT_GUNFIRE_RANGE: f32 = 12_000.0;
const DISTANT_HEAVY_REFERENCE: f32 = 1_600.0;
const DISTANT_HEAVY_RANGE: f32 = 15_000.0;
const DISTANT_EXPLOSION_REFERENCE: f32 = 1_800.0;
const DISTANT_EXPLOSION_RANGE: f32 = 18_000.0;
const DISTANT_LARGE_EXPLOSION_REFERENCE: f32 = 2_400.0;
const DISTANT_CANNON_REFERENCE: f32 = 2_600.0;
const DISTANT_WORLD_REFERENCE: f32 = 1_400.0;
const DISTANT_WORLD_RANGE: f32 = 10_000.0;
const SKY_PROBE_HEIGHT: f32 = 2_048.0;

/// Loud sound categories eligible for delayed distant playback beyond normal spatial range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoudSoundCategory {
    /// Small arms & machine-gun fire (pistols, SMGs, rifles, MG42, Browning, vehicle top MG).
    Gunfire,
    /// Heavy weapon launches (Panzerfaust, Bazooka, mortar launch, rifle grenade, 20mm AA gun).
    HeavyWeapon,
    /// Tank / vehicle main cannon fire.
    Cannon,
    /// Explosions (hand grenades, mines, satchels, dynamite, rockets, mortars, artillery,
    /// airstrikes, vehicle destruction, scripted demolition blasts).
    Explosion { large: bool },
    /// Loud scripted/world cues (alarms, sirens, thunder, map breach/collapse events).
    LoudWorld,
}

impl LoudSoundCategory {
    /// Coarse deduplication family shared with Native [`FarNoiseKind`] cues.
    #[must_use]
    pub const fn dedup_kind(self) -> DistantDedupKind {
        match self {
            Self::Gunfire | Self::HeavyWeapon => DistantDedupKind::Gunfire,
            Self::Cannon => DistantDedupKind::Cannon,
            Self::Explosion { .. } => DistantDedupKind::Explosion,
            Self::LoudWorld => DistantDedupKind::LoudWorld,
        }
    }

    /// Scheduling priority rank (lower = more salient under heavy firefight saturation).
    #[must_use]
    pub const fn priority_rank(self) -> u8 {
        match self {
            Self::Explosion { large: true } => 0,
            Self::Explosion { large: false } | Self::Cannon => 1,
            Self::HeavyWeapon => 2,
            Self::Gunfire => 3,
            Self::LoudWorld => 4,
        }
    }
}

/// Coarse family used to deduplicate snapshot-driven distant sounds against Native [`FarNoise`]
/// cues and rapid local bursts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DistantDedupKind {
    Gunfire,
    Explosion,
    Cannon,
    LoudWorld,
}

impl DistantDedupKind {
    /// Maps a [`FarNoiseKind`] into its deduplication family (`None` for continuous engines).
    #[must_use]
    pub const fn from_far_noise_kind(kind: FarNoiseKind) -> Option<Self> {
        match kind {
            FarNoiseKind::Gunfire => Some(Self::Gunfire),
            FarNoiseKind::Explosion => Some(Self::Explosion),
            FarNoiseKind::Cannon => Some(Self::Cannon),
            FarNoiseKind::Engine => None,
        }
    }
}

/// Acoustic line-of-sight / outdoor visibility between listener and a distant loud source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineOfSight {
    /// Unobstructed straight-line ray between listener and source.
    Direct,
    /// Straight ray hit near the source or a lifted grazing ray cleared low cover (sandbag,
    /// parapet, bunker embrasure lip, slight terrain crest).
    NearLos,
    /// Blocked by terrain or walls while both listener and source are outdoors (diffraction).
    OccludedOutdoor,
    /// Blocked by solid geometry while either listener is enclosed indoors or source is sealed.
    OccludedIndoor,
}

/// Evaluated playback parameters for a delayed distant loud sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistantShotEval {
    /// Linear gain (`0.0..=1.0`) applied to the distant spatial node.
    pub gain: f32,
    /// Air-absorption / occlusion lowpass cutoff (Hz).
    pub cutoff_hz: f32,
    /// Speed-of-sound propagation delay (seconds).
    pub delay_secs: f32,
}

fn file_and_stem(normalized_path: &str) -> (&str, &str) {
    let file = normalized_path
        .rsplit('/')
        .next()
        .unwrap_or(normalized_path);
    let stem = file
        .strip_suffix(".wav")
        .or_else(|| file.strip_suffix(".ogg"))
        .unwrap_or(file);
    (file, stem)
}

/// Returns `true` when `path` names a dedicated distant / echo clip (such as `*_far.wav`,
/// `*_far1.wav`, or `*echo*.wav`), inspecting only the file name so directory names like
/// `sound/far/` are not misclassified.
#[must_use]
pub fn is_far_sample_path(path: &str) -> bool {
    let norm = normalize_sound_path_cow(path);
    let (_, stem) = file_and_stem(&norm);
    if stem.is_empty() {
        return false;
    }
    stem.ends_with("_far")
        || stem.contains("_far_")
        || stem
            .rsplit_once("_far")
            .is_some_and(|(_, tail)| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
        || stem.contains("echo")
}

fn is_explosion_file(file: &str) -> bool {
    file.contains("expl")
        || file.contains("boom")
        || file.contains("blast")
        || file.contains("detonat")
        || (file.contains("bomb") && !file.contains("smoke"))
}

fn is_large_explosion_path(norm: &str, file: &str) -> bool {
    norm.contains("artillery")
        || norm.contains("airstrike")
        || norm.contains("dynamite")
        || norm.contains("mortar")
        || norm.contains("satchel")
        || norm.contains("rocket")
        || norm.contains("tank")
        || norm.contains("vehicle")
        || file.contains("big")
        || file.contains("large")
        || file.contains("huge")
        || file.contains("seawall")
        || file.contains("breach")
}

/// Classifies a spatial sound path into a [`LoudSoundCategory`] eligible for delayed distant
/// playback beyond close spatial range, or `None` for quiet/non-carrying sounds (footsteps,
/// silenced weapons, Sten, knife, reloads, impacts, bounces, speech, UI/music, ambient loops,
/// and already-distant `*_far` clips).
#[must_use]
pub fn classify_loud_sound(path: &str, volume: f32) -> Option<LoudSoundCategory> {
    if !volume.is_finite() || volume <= 0.0 {
        return None;
    }
    let norm = normalize_sound_path_cow(path);
    let p = norm.as_ref();
    if p.is_empty() || is_far_sample_path(p) {
        return None;
    }
    if [
        "sound/player/",
        "sound/chat/",
        "sound/vo/",
        "sound/osp/",
        "sound/menu/",
        "sound/music/",
        "sound/misc/",
        "sound/pickup/",
        "sound/items/",
        "sound/hitsounds/",
        "sound/spree/",
        "sound/movers/",
    ]
    .iter()
    .any(|prefix| p.starts_with(prefix))
    {
        return None;
    }

    let (file, stem) = file_and_stem(p);
    if stem.contains("silence")
        || stem.contains("reload")
        || stem.contains("bounce")
        || stem.contains("heat")
        || stem.contains("throw")
        || stem.contains("timer")
        || stem.contains("smoke")
        || stem.contains("charge")
        || stem.ends_with("_fly")
        || stem.contains("_fly_")
        || stem.starts_with("fly_")
        || stem.ends_with("_on")
        || stem.ends_with("_off")
        || stem == "remote_fire"
        || stem == "fire_dry"
        || stem == "fire_water"
        || stem == "change"
    {
        return None;
    }

    if let Some(rest) = p.strip_prefix("sound/weapons/") {
        if rest.starts_with("sten/")
            || rest.starts_with("knife/")
            || rest.starts_with("flamethrower/")
            || rest.starts_with("impact/")
            || rest.starts_with("misc/")
        {
            return None;
        }
        if is_explosion_file(file) {
            return Some(LoudSoundCategory::Explosion {
                large: is_large_explosion_path(p, file),
            });
        }
        if (rest.starts_with("rocket/")
            || rest.starts_with("mortar/")
            || file.contains("fire_grenade")
            || file.contains("panzer")
            || file.contains("bazooka"))
            && (file.contains("fire") || file.contains("launch") || file.contains("shot"))
        {
            return Some(LoudSoundCategory::HeavyWeapon);
        }
        if file.contains("fire") || file.contains("shot") || file.contains("shoot") {
            return Some(LoudSoundCategory::Gunfire);
        }
        return None;
    }

    if p.starts_with("sound/vehicles/") {
        if is_explosion_file(file) {
            return Some(LoudSoundCategory::Explosion { large: true });
        }
        if file.contains("20mm") {
            return Some(LoudSoundCategory::HeavyWeapon);
        }
        if file.contains("cannon") || file.contains("fire") || file.contains("shot") {
            return Some(LoudSoundCategory::Cannon);
        }
        return None;
    }

    if p.starts_with("sound/world/") {
        if is_explosion_file(file) {
            return Some(LoudSoundCategory::Explosion {
                large: is_large_explosion_path(p, file),
            });
        }
        if file.contains("cannon") || file.contains("artillery") || file.contains("airstrike") {
            return Some(LoudSoundCategory::Cannon);
        }
        if [
            "alarm", "siren", "klaxon", "thunder", "airraid", "breach", "seawall", "demolit",
            "collapse",
        ]
        .iter()
        .any(|k| file.contains(k))
        {
            return Some(LoudSoundCategory::LoudWorld);
        }
        return None;
    }

    // Custom mod paths (e.g. `sound/custom/...`).
    if is_explosion_file(file) {
        return Some(LoudSoundCategory::Explosion {
            large: is_large_explosion_path(p, file),
        });
    }
    if file.contains("cannon") {
        return Some(LoudSoundCategory::Cannon);
    }
    if (file.contains("20mm")
        || file.contains("panzer")
        || file.contains("bazooka")
        || file.contains("mortar")
        || file.contains("rocket"))
        && (file.contains("fire") || file.contains("launch"))
    {
        return Some(LoudSoundCategory::HeavyWeapon);
    }
    if file.contains("_fire") || file.starts_with("fire_") {
        return Some(LoudSoundCategory::Gunfire);
    }
    None
}

/// Preferred stock `*_far.wav` variant for a close fire or explosion clip, or `None` when no
/// dedicated stock far clip exists (so distant playback falls back to the lowpassed source clip).
#[must_use]
pub fn preferred_far_sample(path: &str) -> Option<&'static str> {
    let norm = normalize_sound_path_cow(path);
    let p = norm.as_ref();
    if is_far_sample_path(p) {
        return None;
    }
    let rest = p.strip_prefix("sound/weapons/")?;
    let (file, stem) = file_and_stem(rest);
    if stem.contains("silence") || (stem.contains("grenade") && file.contains("fire")) {
        return None;
    }
    if is_explosion_file(file) {
        return if rest.starts_with("grenade/") {
            Some("sound/weapons/grenade/gren_expl_far.wav")
        } else if rest.starts_with("landmine/") {
            Some("sound/weapons/landmine/mine_expl_far.wav")
        } else if rest.starts_with("satchel/") {
            Some("sound/weapons/satchel/satchel_expl_far.wav")
        } else if rest.starts_with("dynamite/") {
            Some("sound/weapons/dynamite/dynamite_expl_far.wav")
        } else if rest.starts_with("mortar/") {
            Some("sound/weapons/mortar/mortar_expl_far.wav")
        } else if rest.starts_with("artillery/") {
            Some("sound/weapons/artillery/artillery_expl_far.wav")
        } else if rest.starts_with("airstrike/") {
            Some("sound/weapons/airstrike/airstrike_expl_far.wav")
        } else if rest.starts_with("rocket/") {
            Some("sound/weapons/rocket/rocket_expl_far.wav")
        } else {
            None
        };
    }
    if !file.contains("fire") {
        return None;
    }
    if rest.starts_with("luger/") {
        Some("sound/weapons/luger/luger_far.wav")
    } else if rest.starts_with("colt/") {
        Some("sound/weapons/colt/colt_far.wav")
    } else if rest.starts_with("thompson/") {
        Some("sound/weapons/thompson/thompson_far.wav")
    } else if rest.starts_with("mp40/") {
        Some("sound/weapons/mp40/mp40_far.wav")
    } else if rest.starts_with("garand/") {
        Some("sound/weapons/garand/m1_far.wav")
    } else if rest.starts_with("k43/") {
        Some("sound/weapons/k43/k43_far.wav")
    } else if rest.starts_with("fg42/") {
        Some("sound/weapons/fg42/fg42_far.wav")
    } else if rest.starts_with("mg42/") {
        Some("sound/weapons/mg42/mg42_far.wav")
    } else if rest.starts_with("browning/") {
        Some("sound/weapons/browning/browning_far.wav")
    } else {
        None
    }
}

/// Returns `true` when an adjacent `PlaySoundEvent::Spatial` (`echo_path` at `echo_pos_et`) is
/// the stock `CG_FireWeapon` `flashEchoSound` (64 u stick) or `CG_MissileHitWall` explosion `far`
/// clip (400–800 u stick) emitted immediately after a culled distant sound at `primary_pos_et`.
#[must_use]
pub fn is_paired_stock_echo(
    primary_is_entity: bool,
    primary_path: &str,
    primary_pos_et: glam::Vec3,
    echo_path: &str,
    echo_pos_et: glam::Vec3,
    listener_et: glam::Vec3,
) -> bool {
    if !primary_pos_et.is_finite() || !echo_pos_et.is_finite() || !listener_et.is_finite() {
        return false;
    }
    if !is_far_sample_path(echo_path) {
        return false;
    }
    let primary_dist = listener_et.distance(primary_pos_et);
    let echo_dist = listener_et.distance(echo_pos_et);
    if !primary_dist.is_finite()
        || !echo_dist.is_finite()
        || primary_dist <= 1.0
        || echo_dist >= primary_dist * 0.85
    {
        return false;
    }
    let echo_norm = normalize_sound_path_cow(echo_path);
    let (echo_file, _) = file_and_stem(&echo_norm);
    let echo_is_explosion = is_explosion_file(echo_file);

    if primary_is_entity {
        // `CG_FireWeapon` places `flashEchoSound` 64 u from `view_origin` (allow up to 300 u for
        // third-person / vehicle chase camera offset).
        if echo_is_explosion || echo_dist > 300.0 {
            return false;
        }
        let primary_norm = normalize_sound_path_cow(primary_path);
        let (primary_file, _) = file_and_stem(&primary_norm);
        if primary_norm.starts_with("sound/player/")
            || primary_norm.starts_with("sound/chat/")
            || primary_file.contains("reload")
            || primary_file.contains("silence")
        {
            return false;
        }
        true
    } else {
        // `CG_MissileHitWall` places explosion `far` at `impactSoundRange` (typically 400..800 u)
        // along the listener-to-blast ray.
        if !echo_is_explosion || echo_dist > 1_200.0 {
            return false;
        }
        if echo_dist > 200.0 {
            let to_primary = (primary_pos_et - listener_et) / primary_dist;
            let to_echo = (echo_pos_et - listener_et) / echo_dist;
            if to_primary.dot(to_echo) < 0.70 {
                return false;
            }
        }
        true
    }
}

/// Infers [`LoudSoundCategory`] when a culled custom `.weap` clip was paired with a stock/custom
/// `flashEchoSound` or explosion `far` clip.
#[must_use]
pub fn category_for_paired_echo(primary_path: &str, echo_path: &str) -> LoudSoundCategory {
    if let Some(cat) = classify_loud_sound(primary_path, 1.0) {
        return cat;
    }
    let echo_norm = normalize_sound_path_cow(echo_path);
    let (echo_file, _) = file_and_stem(&echo_norm);
    if is_explosion_file(echo_file) {
        LoudSoundCategory::Explosion {
            large: is_large_explosion_path(&echo_norm, echo_file),
        }
    } else {
        LoudSoundCategory::Gunfire
    }
}

/// Probes worldspawn collision (`ClipMap`, id Tech 3 Z-up) for direct / grazing line-of-sight
/// between `listener_et` and `source_et`, falling back to outdoor vs indoor occlusion based on
/// `listener_enclosed` (from `audio::reverb::EnclosureCache`) and an upward sky check at the
/// source.
#[must_use]
pub fn probe_distant_los(
    clip: &ClipMap,
    listener_et: glam::Vec3,
    source_et: glam::Vec3,
    listener_enclosed: f32,
) -> LineOfSight {
    if !listener_et.is_finite() || !source_et.is_finite() {
        return LineOfSight::OccludedIndoor;
    }
    let dist = listener_et.distance(source_et);
    if !dist.is_finite() {
        return LineOfSight::OccludedIndoor;
    }
    if dist < 1.0 {
        return LineOfSight::Direct;
    }

    let start = if clip.point_contents(listener_et, 0) & MASK_SOLID == 0 {
        listener_et
    } else {
        let lifted = listener_et + glam::Vec3::Z * 16.0;
        if clip.point_contents(lifted, 0) & MASK_SOLID == 0 {
            lifted
        } else {
            listener_et
        }
    };
    let target_mid = source_et + glam::Vec3::Z * 32.0;
    let target = if clip.point_contents(target_mid, 0) & MASK_SOLID == 0 {
        target_mid
    } else {
        let low = source_et + glam::Vec3::Z * 8.0;
        if clip.point_contents(low, 0) & MASK_SOLID == 0 {
            low
        } else {
            source_et
        }
    };

    let direct = clip.box_trace(
        start,
        target,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    if !direct.start_solid && !direct.all_solid && direct.fraction.is_finite() {
        if direct.fraction >= 0.99 || direct.surface_flags & SURF_SKY != 0 {
            return LineOfSight::Direct;
        }
        let remaining = (1.0 - direct.fraction) * dist;
        if direct.fraction >= 0.92 && remaining <= 160.0 {
            return LineOfSight::NearLos;
        }
    }

    // Grazing ray over low cover (sandbags, parapet, trench/bunker lip, dune crest).
    let start_high = start + glam::Vec3::Z * 24.0;
    let start_high = if clip.point_contents(start_high, 0) & MASK_SOLID == 0 {
        start_high
    } else {
        start
    };
    let target_high = source_et + glam::Vec3::Z * 96.0;
    if clip.point_contents(target_high, 0) & MASK_SOLID == 0 {
        let grazing = clip.box_trace(
            start_high,
            target_high,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        if !grazing.start_solid
            && !grazing.all_solid
            && grazing.fraction.is_finite()
            && (grazing.fraction >= 0.98 || grazing.surface_flags & SURF_SKY != 0)
        {
            return LineOfSight::NearLos;
        }
    }

    let listener_outdoor =
        listener_enclosed.is_finite() && listener_enclosed < OUTDOOR_ENCLOSURE_THRESHOLD;
    if !listener_outdoor {
        return LineOfSight::OccludedIndoor;
    }

    let sky_end = target + glam::Vec3::Z * SKY_PROBE_HEIGHT;
    let sky = clip.box_trace(
        target,
        sky_end,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    let source_has_sky = !sky.start_solid
        && !sky.all_solid
        && sky.fraction.is_finite()
        && (sky.fraction >= 1.0 || sky.surface_flags & SURF_SKY != 0);
    if source_has_sky {
        LineOfSight::OccludedOutdoor
    } else {
        LineOfSight::OccludedIndoor
    }
}

/// `(reference, max_range, base_level)` for a [`LoudSoundCategory`] over direct outdoor LOS.
#[must_use]
pub const fn loud_category_profile(category: LoudSoundCategory) -> (f32, f32, f32) {
    match category {
        LoudSoundCategory::Gunfire => (DISTANT_GUNFIRE_REFERENCE, DISTANT_GUNFIRE_RANGE, 0.68),
        LoudSoundCategory::HeavyWeapon => (DISTANT_HEAVY_REFERENCE, DISTANT_HEAVY_RANGE, 0.78),
        LoudSoundCategory::Cannon => (DISTANT_CANNON_REFERENCE, FAR_CANNON_RANGE, 0.95),
        LoudSoundCategory::Explosion { large: false } => {
            (DISTANT_EXPLOSION_REFERENCE, DISTANT_EXPLOSION_RANGE, 0.85)
        }
        LoudSoundCategory::Explosion { large: true } => {
            (DISTANT_LARGE_EXPLOSION_REFERENCE, FAR_EXPLOSION_RANGE, 0.98)
        }
        LoudSoundCategory::LoudWorld => (DISTANT_WORLD_REFERENCE, DISTANT_WORLD_RANGE, 0.65),
    }
}

/// Evaluates linear gain, air-absorption / occlusion lowpass cutoff, and speed-of-sound delay for
/// a loud distant sound. Returns `None` when occluded to silence or below
/// [`DISTANT_MIN_AUDIBLE_GAIN`].
#[must_use]
pub fn evaluate_distant_sound(
    category: LoudSoundCategory,
    distance: f32,
    event_volume: f32,
    los: LineOfSight,
    uses_baked_far_sample: bool,
) -> Option<DistantShotEval> {
    if !distance.is_finite() || distance <= 0.0 || !event_volume.is_finite() || event_volume <= 0.0
    {
        return None;
    }
    let (reference, base_range, base_level) = loud_category_profile(category);
    let (range_scale, gain_scale, max_cutoff_hz) = match los {
        LineOfSight::Direct => (1.0, 1.0, NO_MUFFLE_CUTOFF_HZ),
        LineOfSight::NearLos => (0.85, 0.82, NEAR_LOS_CUTOFF_MAX_HZ),
        LineOfSight::OccludedOutdoor => match category {
            LoudSoundCategory::Explosion { .. } | LoudSoundCategory::Cannon => {
                (0.70, 0.62, OCCLUDED_OUTDOOR_CUTOFF_HZ)
            }
            LoudSoundCategory::HeavyWeapon => (0.60, 0.48, OCCLUDED_OUTDOOR_CUTOFF_HZ),
            LoudSoundCategory::Gunfire | LoudSoundCategory::LoudWorld => {
                (0.50, 0.38, OCCLUDED_OUTDOOR_CUTOFF_HZ)
            }
        },
        LineOfSight::OccludedIndoor => match category {
            LoudSoundCategory::Explosion { large: true } => {
                (0.45, 0.35, OCCLUDED_INDOOR_CUTOFF_HZ + 50.0)
            }
            LoudSoundCategory::Explosion { large: false } | LoudSoundCategory::Cannon => {
                (0.35, 0.22, OCCLUDED_INDOOR_CUTOFF_HZ - 50.0)
            }
            LoudSoundCategory::Gunfire
            | LoudSoundCategory::HeavyWeapon
            | LoudSoundCategory::LoudWorld => return None,
        },
    };

    let effective_range = (base_range * range_scale).max(reference + 1.0);
    let dist_gain = far_distance_gain(distance, reference, effective_range);
    let gain = (dist_gain * base_level * gain_scale * event_volume.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if !gain.is_finite() || gain < DISTANT_MIN_AUDIBLE_GAIN {
        return None;
    }

    let t = ((distance - reference) / (effective_range - reference)).clamp(0.0, 1.0);
    let near_hz = if uses_baked_far_sample {
        DIRECT_LOS_CUTOFF_NEAR_HZ
    } else {
        DIRECT_LOS_CUTOFF_NEAR_HZ * 0.82
    };
    let air_cutoff = near_hz * (FAR_CUTOFF_FAR_HZ / near_hz).powf(t);
    let cutoff_hz = air_cutoff
        .min(max_cutoff_hz)
        .clamp(120.0, NO_MUFFLE_CUTOFF_HZ);

    Some(DistantShotEval {
        gain,
        cutoff_hz,
        delay_secs: propagation_delay_secs(distance),
    })
}
