//! `.sps` map speaker scripts (ET:Legacy `game/bg_sscript.c` `BG_LoadSpeakerScript`,
//! `cgame/cg_sound.c` `CG_AddScriptSpeakers`): looped and timed ambient emitters.

use bevy::prelude::*;

use crate::audio::scripts::tokenize_script;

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

    /// Whether the speaker plays without spatialization.
    #[must_use]
    pub fn is_global(&self) -> bool {
        self.broadcast == SpeakerBroadcast::Global
    }
}

/// Parses `speakerScript { speakerDef { ... } ... }`.
///
/// # Errors
/// Returns a description of the first syntax error, like `BG_SS_ParseError`.
pub fn parse_speaker_script(text: &str) -> Result<Vec<SpeakerDef>, String> {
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
                speakers.push(parse_speaker_def(&mut it)?);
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
                    *c = it
                        .next()
                        .and_then(|s| s.parse().ok())
                        .ok_or("expected origin vector")?;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerAction {
    /// Flip `activated`.
    Toggle,
    /// Activate.
    On,
    /// Deactivate.
    Off,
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
            })
            .collect();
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

    /// One `CG_AddScriptSpeakers` pass: returns emitter changes and one-shots to fire.
    pub fn tick(&mut self, now_ms: f64, mut crandom: impl FnMut() -> f32) -> Vec<SpeakerCue> {
        let mut cues = Vec::new();
        for (i, s) in self.speakers.iter_mut().enumerate() {
            if s.def.noise.is_empty() {
                continue;
            }
            if s.def.looped == SpeakerLoop::No {
                if now_ms >= s.next_activate_ms && (s.def.wait > 0 || s.def.random > 0) {
                    s.active = true;
                    s.next_activate_ms = now_ms
                        + f64::from(s.def.wait)
                        + f64::from(s.def.random) * f64::from(crandom());
                }
                if s.active {
                    cues.push(SpeakerCue::PlayOnce(i));
                    s.active = false;
                }
            } else if s.active && s.emitter.is_none() {
                cues.push(SpeakerCue::StartLoop(i));
            } else if !s.active && s.emitter.is_some() {
                cues.push(SpeakerCue::StopLoop(i));
            }
        }
        cues
    }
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
        let cues = speakers.tick(0.0, || 0.0);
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
        assert!(speakers.tick(4000.0, || 0.0).is_empty());
        assert_eq!(speakers.tick(5000.0, || 0.0), vec![SpeakerCue::PlayOnce(3)]);
        // Triggered looped-off speaker.
        speakers.command(ScriptSpeakerCommand {
            index: 2,
            action: SpeakerAction::Toggle,
        });
        assert_eq!(
            speakers.tick(5001.0, || 0.0),
            vec![SpeakerCue::StartLoop(2)]
        );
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
