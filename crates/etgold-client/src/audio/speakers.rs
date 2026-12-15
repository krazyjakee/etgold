//! `.sps` map speaker scripts (ET:Legacy `game/bg_sscript.c` `BG_LoadSpeakerScript`,
//! `cgame/cg_sound.c` `CG_AddScriptSpeakers`): looped and timed ambient emitters.

use bevy::prelude::*;
use etgold_bsp::BspMap;

use crate::audio::channels::{
    FULL_VOLUME_RANGE_FRACTION, SOUND_RANGE_DEFAULT, effective_range, et_distance_gain,
};
use crate::audio::scripts::tokenize_script;

/// Maximum simultaneous looping map `.sps` emitters kept live around the listener.
///
/// Matches the voice budget of [`crate::audio::buses::AmbientSpatialPool`] (`4..=32`) with
/// headroom for transitions so maps with 80–230 `.sps` speakers (such as `oasis`, `battery`, and
/// `radar`) never overflow the pool or thrash voices.
pub const MAX_ACTIVE_AMBIENT_LOOPS: usize = 24;

/// Hysteresis multiplier applied to already-playing looping speakers so walking across a
/// speaker's audible range boundary does not rapidly stop and restart it.
const LOOP_STOP_HYSTERESIS: f32 = 1.12;

/// `looped` value (`speakerLoopType_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeakerLoop {
    /// `S_LT_NOT_LOOPED`: one-shot, fired by `wait` / `random` timers or script triggers.
    #[default]
    No,
    /// `S_LT_LOOPED_ON`: looping and active at map load.
    On,
    /// `S_LT_LOOPED_OFF`: looping, inactive until triggered.
    Off,
}

/// `broadcast` value (`speakerBroadcastType_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeakerBroadcast {
    /// `S_BT_LOCAL`: positional, PVS-culled in ET (played positionally here).
    #[default]
    Local,
    /// `S_BT_GLOBAL`: heard everywhere at full volume.
    Global,
    /// `S_BT_NOPVS`: positional without PVS culling.
    NoPvs,
}

/// One `speakerDef` (`bg_speaker_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerDef {
    /// `noise` sound file.
    pub noise: String,
    /// `origin` in native Z-up world units.
    pub origin: glam::Vec3,
    /// `targetname`.
    pub targetname: String,
    /// Loop mode.
    pub looped: SpeakerLoop,
    /// Broadcast mode.
    pub broadcast: SpeakerBroadcast,
    /// Base retrigger delay in ms.
    pub wait: i32,
    /// Random retrigger jitter in ms.
    pub random: i32,
    /// Volume (`127` default; loops use `volume / 256`, one-shots `volume / 127`).
    pub volume: i32,
    /// Audible range (`1250` default).
    pub range: i32,
}

impl Default for SpeakerDef {
    fn default() -> Self {
        Self {
            noise: String::new(),
            origin: glam::Vec3::ZERO,
            targetname: String::new(),
            looped: SpeakerLoop::No,
            broadcast: SpeakerBroadcast::Local,
            wait: 0,
            random: 0,
            volume: 127,
            range: 1250,
        }
    }
}

impl SpeakerDef {
    /// Linear gain: loops mix at `volume / 256` of a 127 master, one-shots at `volume / 127`.
    #[must_use]
    pub fn gain(&self) -> f32 {
        let scale = if self.looped == SpeakerLoop::No {
            127.0
        } else {
            256.0
        };
        (self.volume as f32 / scale).clamp(0.0, 1.0)
    }

    /// Attenuation range used at playback (`CG_PlayScriptSpeaker`): loops use the speaker's
    /// `range` (`trap_S_AddRealLoopingSound`), one-shots `trap_S_StartSoundVControl`, which
    /// always attenuates over `SOUND_RANGE_DEFAULT`.
    #[must_use]
    pub fn playback_range(&self) -> f32 {
        if self.looped == SpeakerLoop::No {
            SOUND_RANGE_DEFAULT
        } else {
            effective_range(self.range as f32)
        }
    }

    /// Whether the speaker plays without spatialization.
    #[must_use]
    pub fn is_global(&self) -> bool {
        self.broadcast == SpeakerBroadcast::Global
    }
}

/// Parses `speakerScript { speakerDef { ... } ... }`.
///
/// # Errors
/// Maximum speaker script byte length accepted (2 MiB).
const MAX_SPEAKER_SCRIPT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum `speakerDef` entries accepted from a single `.sps` file.
const MAX_SPEAKER_DEFS: usize = 2_048;

/// Returns a description of the first syntax error, like `BG_SS_ParseError`.
pub fn parse_speaker_script(text: &str) -> Result<Vec<SpeakerDef>, String> {
    if text.len() > MAX_SPEAKER_SCRIPT_BYTES {
        return Err("speaker script exceeds maximum size".into());
    }
    let tokens: Vec<String> = tokenize_script(text).into_iter().map(|t| t.text).collect();
    let mut it = tokens.iter().map(String::as_str);
    if !it
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("speakerScript"))
    {
        return Err("expected 'speakerScript'".into());
    }
    if it.next() != Some("{") {
        return Err("expected '{'".into());
    }
    let mut speakers = Vec::new();
    loop {
        match it.next() {
            None | Some("}") => break,
            Some(t) if t.eq_ignore_ascii_case("speakerDef") => {
                let def = parse_speaker_def(&mut it)?;
                if speakers.len() < MAX_SPEAKER_DEFS {
                    speakers.push(def);
                }
            }
            Some(t) => return Err(format!("unknown token '{t}'")),
        }
    }
    Ok(speakers)
}

fn parse_speaker_def<'a>(it: &mut impl Iterator<Item = &'a str>) -> Result<SpeakerDef, String> {
    if it.next() != Some("{") {
        return Err("expected '{'".into());
    }
    let mut def = SpeakerDef::default();
    let int = |v: Option<&str>, what: &str| -> Result<i32, String> {
        v.and_then(|s| s.parse::<f32>().ok())
            .map(|f| f as i32)
            .ok_or_else(|| format!("expected {what} value"))
    };
    while let Some(key) = it.next() {
        if key == "}" {
            break;
        }
        match key.to_ascii_lowercase().as_str() {
            "noise" => def.noise = it.next().ok_or("expected sound filename")?.to_owned(),
            "targetname" => def.targetname = it.next().ok_or("expected targetname")?.to_owned(),
            "origin" => {
                let mut v = [0.0f32; 3];
                for c in &mut v {
                    let parsed: f32 = it
                        .next()
                        .and_then(|s| s.parse().ok())
                        .ok_or("expected origin vector")?;
                    if !parsed.is_finite() {
                        return Err("non-finite speaker origin".into());
                    }
                    *c = parsed;
                }
                def.origin = glam::Vec3::from_array(v);
            }
            "looped" => {
                def.looped = match it.next().map(str::to_ascii_lowercase).as_deref() {
                    Some("no") => SpeakerLoop::No,
                    Some("on") => SpeakerLoop::On,
                    Some("off") => SpeakerLoop::Off,
                    other => return Err(format!("unknown loop value '{other:?}'")),
                };
            }
            "broadcast" => {
                def.broadcast = match it.next().map(str::to_ascii_lowercase).as_deref() {
                    Some("no") => SpeakerBroadcast::Local,
                    Some("global") => SpeakerBroadcast::Global,
                    Some("nopvs") => SpeakerBroadcast::NoPvs,
                    other => return Err(format!("unknown broadcast value '{other:?}'")),
                };
            }
            "wait" => def.wait = int(it.next(), "wait")?.max(0),
            "random" => def.random = int(it.next(), "random")?.max(0),
            "volume" => def.volume = int(it.next(), "volume")?.clamp(0, 65535),
            "range" => def.range = int(it.next(), "range")?.max(0),
            other => return Err(format!("unknown token '{other}'")),
        }
    }
    Ok(def)
}

/// Requests loading `sound/maps/<map>.sps` and `<map>.sounds` (sent automatically for every
/// `LoadMapRequest`; may also be written directly).
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct SpeakerScriptLoad {
    /// Bare map name (`"oasis"`).
    pub map: String,
}

/// Script speaker trigger (`EV_ALERT_SPEAKER`: `CG_ToggleActiveOnScriptSpeaker` & co).
#[derive(Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptSpeakerCommand {
    /// Speaker index in file order.
    pub index: usize,
    /// What to do.
    pub action: SpeakerAction,
}

/// [`ScriptSpeakerCommand`] action.
pub type SpeakerAction = etgold_cgame::ScriptSpeakerAction;

/// Listener pose and optional BSP visibility data used to cull map `.sps` speakers to the
/// audible neighborhood (`CG_AddScriptSpeakers`).
#[derive(Clone, Copy)]
pub struct SpeakerListener<'a> {
    /// Listener origin in native ET Z-up world units.
    pub origin_et: glam::Vec3,
    /// Optional loaded BSP for `broadcast "no"` PVS checks.
    pub bsp: Option<&'a BspMap>,
    /// Precomputed BSP cluster of `origin_et` (`< 0` when outside the BSP or no BSP is loaded).
    pub cluster: i32,
}

impl<'a> SpeakerListener<'a> {
    /// Builds a listener snapshot from a Z-up world origin and optional BSP map.
    #[must_use]
    pub fn new(origin_et: glam::Vec3, bsp: Option<&'a BspMap>) -> Self {
        let cluster = bsp.map_or(-1, |b| b.point_cluster(origin_et));
        Self {
            origin_et,
            bsp,
            cluster,
        }
    }
}

/// Runtime state of one speaker.
#[derive(Debug, Clone)]
pub struct SpeakerRuntime {
    /// Parsed definition.
    pub def: SpeakerDef,
    /// `activated` flag.
    pub active: bool,
    /// Next timed activation (`nextActivateTime`, ms).
    pub next_activate_ms: f64,
    /// Looping emitter, when playing.
    pub emitter: Option<Entity>,
    /// Cached BSP leaf cluster of `def.origin` (`None` until resolved against a loaded BSP).
    pub pvs_cluster: Option<i32>,
}

/// What a speaker needs this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerCue {
    /// Spawn the looping emitter.
    StartLoop(usize),
    /// Despawn the looping emitter.
    StopLoop(usize),
    /// Fire the one-shot sound.
    PlayOnce(usize),
}

/// Speakers of the current map.
#[derive(Resource, Debug, Default)]
pub struct ScriptSpeakers {
    /// Speakers in file order.
    pub speakers: Vec<SpeakerRuntime>,
    /// Monotonic generation bumped whenever [`Self::load`] or [`Self::clear`] mutates the speaker
    /// set so callers can detect map/script reloads without deref-mutting this resource.
    generation: u64,
    /// Earliest scheduled `next_activate_ms` among timed one-shot speakers, if any.
    next_due_oneshot_ms: Option<f64>,
    /// Reusable per-frame scratch buffers for [`Self::tick_for_listener_into`].
    play_once_scratch: Vec<bool>,
    loop_candidates_scratch: Vec<(usize, bool, f32)>,
    want_loop_scratch: Vec<bool>,
}

impl ScriptSpeakers {
    /// Replaces the speaker set (`activated` starts true for `looped "on"`).
    pub fn load(&mut self, defs: Vec<SpeakerDef>) {
        self.speakers = defs
            .into_iter()
            .map(|def| SpeakerRuntime {
                active: def.looped == SpeakerLoop::On,
                def,
                next_activate_ms: 0.0,
                emitter: None,
                pvs_cluster: None,
            })
            .collect();
        self.generation = self.generation.wrapping_add(1);
        self.next_due_oneshot_ms = self
            .speakers
            .iter()
            .any(|s| {
                !s.def.noise.is_empty()
                    && s.def.looped == SpeakerLoop::No
                    && (s.def.wait > 0 || s.def.random > 0)
            })
            .then_some(0.0);
    }

    /// Stops and despawns all active speaker emitters and clears the speaker list
    /// (e.g., on map change or disconnect).
    pub fn clear(&mut self, commands: &mut Commands) {
        for speaker in &mut self.speakers {
            if let Some(entity) = speaker.emitter.take() {
                crate::audio::playback::despawn_sound(commands, entity);
            }
        }
        self.speakers.clear();
        self.generation = self.generation.wrapping_add(1);
        self.next_due_oneshot_ms = None;
    }

    /// Monotonic generation bumped on [`Self::load`] and [`Self::clear`].
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Earliest due activation timestamp (ms) among timed one-shot speakers, if any.
    #[must_use]
    pub fn next_due_oneshot_ms(&self) -> Option<f64> {
        self.next_due_oneshot_ms
    }

    /// Number of looping emitters active right after load.
    #[must_use]
    pub fn initial_ambient_count(&self) -> usize {
        self.speakers
            .iter()
            .filter(|s| s.def.looped == SpeakerLoop::On && !s.def.noise.is_empty())
            .count()
    }

    /// Applies a trigger.
    pub fn command(&mut self, cmd: ScriptSpeakerCommand) {
        if let Some(s) = self.speakers.get_mut(cmd.index) {
            s.active = match cmd.action {
                SpeakerAction::Toggle => !s.active,
                SpeakerAction::On => true,
                SpeakerAction::Off => false,
            };
        }
    }

    /// One `CG_AddScriptSpeakers` pass with listener distance, BSP PVS (`broadcast "no"`), and
    /// [`MAX_ACTIVE_AMBIENT_LOOPS`] voice-budget culling (no distance / PVS culling without a
    /// `listener`).
    pub fn tick_for_listener(
        &mut self,
        now_ms: f64,
        listener: Option<SpeakerListener<'_>>,
        crandom: impl FnMut() -> f32,
    ) -> Vec<SpeakerCue> {
        let mut cues = Vec::new();
        self.tick_for_listener_into(now_ms, listener, crandom, &mut cues);
        cues
    }

    /// Like [`Self::tick_for_listener`], writing resulting cues into a caller-owned scratch
    /// buffer to avoid per-tick allocations.
    pub fn tick_for_listener_into(
        &mut self,
        now_ms: f64,
        listener: Option<SpeakerListener<'_>>,
        mut crandom: impl FnMut() -> f32,
        out: &mut Vec<SpeakerCue>,
    ) {
        out.clear();
        let len = self.speakers.len();
        self.play_once_scratch.clear();
        self.play_once_scratch.resize(len, false);
        // `(speaker_index, is_global, effective_loudness)` for active & audible looping speakers.
        self.loop_candidates_scratch.clear();
        let mut next_due: Option<f64> = None;

        for (i, s) in self.speakers.iter_mut().enumerate() {
            if s.def.noise.is_empty() {
                continue;
            }

            if s.def.looped == SpeakerLoop::No {
                let has_timer = s.def.wait > 0 || s.def.random > 0;
                if has_timer {
                    if now_ms >= s.next_activate_ms {
                        s.active = true;
                        let delay = (f64::from(s.def.wait)
                            + f64::from(s.def.random) * f64::from(crandom()))
                        .max(50.0);
                        s.next_activate_ms = now_ms + delay;
                    }
                    next_due = Some(
                        next_due.map_or(s.next_activate_ms, |prev| prev.min(s.next_activate_ms)),
                    );
                }
                if !s.active {
                    continue;
                }
                s.active = false;
                let audible = match listener {
                    None => true,
                    Some(_) if s.def.is_global() => true,
                    Some(l) => {
                        let range = s.def.playback_range();
                        let cutoff = range * (1.0 + FULL_VOLUME_RANGE_FRACTION);
                        let dist_sq = l.origin_et.distance_squared(s.def.origin);
                        if cutoff <= 0.0 || !dist_sq.is_finite() || dist_sq > cutoff * cutoff {
                            false
                        } else {
                            speaker_pvs_visible(s, l)
                        }
                    }
                };
                if audible {
                    self.play_once_scratch[i] = true;
                }
                continue;
            }

            if !s.active {
                continue;
            }

            let is_global = s.def.is_global();
            let loudness = match listener {
                None => Some(s.def.gain()),
                Some(_) if is_global => Some(s.def.gain()),
                Some(l) => {
                    // Cull with squared distance before taking `sqrt` or checking BSP PVS.
                    let range = s.def.playback_range();
                    let max_dist = range * (1.0 + FULL_VOLUME_RANGE_FRACTION);
                    let cutoff = if s.emitter.is_some() {
                        max_dist * LOOP_STOP_HYSTERESIS
                    } else {
                        max_dist
                    };
                    let dist_sq = l.origin_et.distance_squared(s.def.origin);
                    if cutoff <= 0.0
                        || !dist_sq.is_finite()
                        || dist_sq > cutoff * cutoff
                        || !speaker_pvs_visible(s, l)
                    {
                        None
                    } else {
                        let atten = et_distance_gain(dist_sq.sqrt(), range);
                        Some(s.def.gain() * atten.max(1e-4))
                    }
                }
            };
            if let Some(loudness) = loudness {
                self.loop_candidates_scratch.push((i, is_global, loudness));
            }
        }

        self.next_due_oneshot_ms = next_due;

        if self.loop_candidates_scratch.len() > MAX_ACTIVE_AMBIENT_LOOPS {
            self.loop_candidates_scratch.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| a.0.cmp(&b.0))
            });
            self.loop_candidates_scratch
                .truncate(MAX_ACTIVE_AMBIENT_LOOPS);
        }

        self.want_loop_scratch.clear();
        self.want_loop_scratch.resize(len, false);
        for &(i, _, _) in &self.loop_candidates_scratch {
            self.want_loop_scratch[i] = true;
        }

        // Emit StopLoop before StartLoop so freed pool slots are released before starting new ones.
        for (i, s) in self.speakers.iter().enumerate() {
            if s.def.looped != SpeakerLoop::No && !self.want_loop_scratch[i] && s.emitter.is_some()
            {
                out.push(SpeakerCue::StopLoop(i));
            }
        }
        for (i, s) in self.speakers.iter().enumerate() {
            if self.play_once_scratch[i] {
                out.push(SpeakerCue::PlayOnce(i));
            } else if s.def.looped != SpeakerLoop::No
                && self.want_loop_scratch[i]
                && s.emitter.is_none()
            {
                out.push(SpeakerCue::StartLoop(i));
            }
        }
    }
}

fn speaker_pvs_visible(s: &mut SpeakerRuntime, l: SpeakerListener<'_>) -> bool {
    if s.def.broadcast != SpeakerBroadcast::Local {
        return true;
    }
    let Some(bsp) = l.bsp else {
        return true;
    };
    let spk_cluster = *s
        .pvs_cluster
        .get_or_insert_with(|| bsp.point_cluster(s.def.origin));
    l.cluster < 0 || spk_cluster < 0 || bsp.is_cluster_visible(l.cluster, spk_cluster)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &str = r#"speakerScript
{
	speakerDef {
		noise "sound/world/desert.wav"
		origin -117.20 1832.57 -82.41
		looped "on"
		broadcast "no"
		volume 256
		range 2000
	}
	speakerDef {
		noise "sound/world/crickets_02.wav"
		origin 2863.69 3082.63 -539.77
		looped "on"
		broadcast "nopvs"
	}
	speakerDef {
		noise "sound/world/siren.wav"
		origin 0 0 0
		looped "off"
		targetname "siren"
		broadcast "global"
	}
	speakerDef {
		noise "sound/world/bird.wav"
		origin 10 20 30
		looped "no"
		wait 5000
		random 1000
	}
}"#;

    #[test]
    fn one_shot_speakers_cull_and_play_over_the_default_range() {
        // `CG_PlayScriptSpeaker`: one-shots use `trap_S_StartSoundVControl` (SOUND_RANGE_DEFAULT),
        // only loops pass the speaker `range` (`trap_S_AddRealLoopingSound`).
        let one_shot = SpeakerDef {
            range: 300,
            ..SpeakerDef::default()
        };
        assert_eq!(one_shot.playback_range(), SOUND_RANGE_DEFAULT);
        let looped = SpeakerDef {
            looped: SpeakerLoop::On,
            range: 300,
            ..SpeakerDef::default()
        };
        assert_eq!(looped.playback_range(), 300.0);
        // A one-shot 800 units away is heard (inside 1250) even with `range 300`.
        let mut speakers = ScriptSpeakers::default();
        speakers.load(vec![SpeakerDef {
            noise: "sound/world/bird.wav".to_owned(),
            origin: glam::Vec3::new(800.0, 0.0, 0.0),
            wait: 1000,
            range: 300,
            broadcast: SpeakerBroadcast::NoPvs,
            ..SpeakerDef::default()
        }]);
        let listener = SpeakerListener::new(glam::Vec3::ZERO, None);
        let cues = speakers.tick_for_listener(0.0, Some(listener), || 0.0);
        assert_eq!(cues, vec![SpeakerCue::PlayOnce(0)]);
    }

    #[test]
    fn parses_sps_and_spawns_ambient_emitters() {
        let defs = parse_speaker_script(SPS).unwrap();
        assert_eq!(defs.len(), 4);
        assert_eq!(defs[0].range, 2000);
        assert_eq!(defs[0].volume, 256);
        assert!((defs[0].gain() - 1.0).abs() < 1e-6);
        assert_eq!(defs[1].range, 1250);
        assert_eq!(defs[1].broadcast, SpeakerBroadcast::NoPvs);
        assert!(defs[2].is_global());
        assert_eq!(defs[3].origin, glam::Vec3::new(10.0, 20.0, 30.0));

        let mut speakers = ScriptSpeakers::default();
        speakers.load(defs);
        // The stock-style script spawns two ambient loops at load.
        assert_eq!(speakers.initial_ambient_count(), 2);
        let cues = speakers.tick_for_listener(0.0, None, || 0.0);
        assert_eq!(
            cues,
            vec![
                SpeakerCue::StartLoop(0),
                SpeakerCue::StartLoop(1),
                SpeakerCue::PlayOnce(3)
            ]
        );
        // Timed one-shot re-arms after wait (+/- random).
        speakers.speakers[0].emitter = Some(Entity::PLACEHOLDER);
        speakers.speakers[1].emitter = Some(Entity::PLACEHOLDER);
        assert!(speakers.tick_for_listener(4000.0, None, || 0.0).is_empty());
        assert_eq!(
            speakers.tick_for_listener(5000.0, None, || 0.0),
            vec![SpeakerCue::PlayOnce(3)]
        );
        // Triggered looped-off speaker.
        speakers.command(ScriptSpeakerCommand {
            index: 2,
            action: SpeakerAction::Toggle,
        });
        assert_eq!(
            speakers.tick_for_listener(5001.0, None, || 0.0),
            vec![SpeakerCue::StartLoop(2)]
        );
    }

    #[test]
    #[allow(clippy::vec_init_then_push)] // one commented fixture per index reads clearer
    fn listener_culling_respects_range_hysteresis_global_and_loop_cap() {
        let mut defs = Vec::new();
        // 0: nearby local loop (within range 600)
        defs.push(SpeakerDef {
            noise: "sound/world/near.wav".into(),
            origin: glam::Vec3::new(100.0, 0.0, 0.0),
            looped: SpeakerLoop::On,
            broadcast: SpeakerBroadcast::Local,
            volume: 256,
            range: 600,
            ..Default::default()
        });
        // 1: far local loop (outside range 600)
        defs.push(SpeakerDef {
            noise: "sound/world/far.wav".into(),
            origin: glam::Vec3::new(5000.0, 0.0, 0.0),
            looped: SpeakerLoop::On,
            broadcast: SpeakerBroadcast::Local,
            volume: 256,
            range: 600,
            ..Default::default()
        });
        // 2: global loop far away (always audible)
        defs.push(SpeakerDef {
            noise: "sound/world/global.wav".into(),
            origin: glam::Vec3::new(9000.0, 0.0, 0.0),
            looped: SpeakerLoop::On,
            broadcast: SpeakerBroadcast::Global,
            volume: 127,
            range: 100,
            ..Default::default()
        });

        let mut speakers = ScriptSpeakers::default();
        speakers.load(defs);
        let at_origin = SpeakerListener::new(glam::Vec3::ZERO, None);
        let cues = speakers.tick_for_listener(0.0, Some(at_origin), || 0.0);
        assert_eq!(
            cues,
            vec![SpeakerCue::StartLoop(0), SpeakerCue::StartLoop(2)]
        );

        // Mark emitters active; moving just outside range stays inside hysteresis
        // (600 * 1.064 * 1.12 ≈ 715).
        speakers.speakers[0].emitter = Some(Entity::PLACEHOLDER);
        speakers.speakers[2].emitter = Some(Entity::PLACEHOLDER);
        let edge = SpeakerListener::new(glam::Vec3::new(760.0, 0.0, 0.0), None);
        assert!(
            speakers
                .tick_for_listener(100.0, Some(edge), || 0.0)
                .is_empty()
        );

        // Moving well out of range stops speaker 0, while global speaker 2 stays active.
        let far_away = SpeakerListener::new(glam::Vec3::new(2000.0, 0.0, 0.0), None);
        assert_eq!(
            speakers.tick_for_listener(200.0, Some(far_away), || 0.0),
            vec![SpeakerCue::StopLoop(0)]
        );

        // Voice cap: 40 audible loops never spawn more than MAX_ACTIVE_AMBIENT_LOOPS.
        let many: Vec<SpeakerDef> = (0..40)
            .map(|i| SpeakerDef {
                noise: "sound/world/desert.wav".into(),
                origin: glam::Vec3::new(i as f32 * 10.0, 0.0, 0.0),
                looped: SpeakerLoop::On,
                broadcast: SpeakerBroadcast::NoPvs,
                volume: 256,
                range: 2000,
                ..Default::default()
            })
            .collect();
        speakers.load(many);
        let cues = speakers.tick_for_listener(0.0, Some(at_origin), || 0.0);
        assert_eq!(cues.len(), MAX_ACTIVE_AMBIENT_LOOPS);
        assert!(cues.iter().all(|c| matches!(c, SpeakerCue::StartLoop(_))));
    }

    #[test]
    fn rejects_bad_speaker_scripts() {
        assert!(parse_speaker_script("soundScript { }").is_err());
        assert!(parse_speaker_script("speakerScript { speakerDef { looped maybe } }").is_err());
        assert!(
            parse_speaker_script("speakerScript { }")
                .unwrap()
                .is_empty()
        );
    }
}
