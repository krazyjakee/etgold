//! Native map rules. Source TOML is embedded in the manifest so VFS selection,
//! pure checks, loose builds and demo playback all see the same definition.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use glam::Vec3;
use serde::Deserialize;

// Read-only compatibility for previously distributed v1 packs and recorded demos.
// An embedded scenario always wins, even if the pack reuses an old name.
fn legacy_source(name: &str) -> Option<&'static str> {
    match name {
        "norddal" => Some(include_str!("scenario/legacy/norddal.toml")),
        "dublonisland" => Some(include_str!("scenario/legacy/dublonisland.toml")),
        "ironvalley" => Some(include_str!("scenario/legacy/ironvalley.toml")),
        _ => None,
    }
}

pub const FORMAT: u32 = 2;
pub const MAX_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub version: u32,
    #[serde(skip)]
    pub digest: u32,
    #[serde(skip)]
    pub legacy: bool,
    #[serde(default)]
    pub zones: BTreeMap<String, Zone>,
    #[serde(default)]
    pub hold: Vec<Hold>,
    pub escort: Option<Escort>,
    #[serde(default)]
    pub cue: Vec<Cue>,
    #[serde(default)]
    pub radio: Radio,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zone {
    pub centre: Vec3,
    pub half: Vec3,
}

impl Zone {
    pub fn contains(&self, p: Vec3) -> bool {
        (p - self.centre).abs().cmple(self.half).all()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    #[default]
    Axis,
    Allies,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub id: String,
    pub zone: String,
    pub team: Side,
    pub duration_ms: i32,
    pub max_contributors: usize,
    pub hud_label: String,
    #[serde(default)]
    pub secondary: bool,
    pub on_complete_target: Option<String>,
    pub requires: Option<String>,
    #[serde(default)]
    pub win: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cue {
    pub on: String,
    pub team: Side,
    pub sound: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Radio {
    pub sites: BTreeMap<String, String>,
    pub kinds: BTreeMap<String, String>,
    pub groups: BTreeMap<String, String>,
    pub clips: BTreeMap<String, (String, i32)>,
    pub escort: bool,
    pub sectors: BTreeMap<String, String>,
    pub points: BTreeMap<String, String>,
    pub orders: BTreeMap<String, String>,
    pub aliases: BTreeMap<String, String>,
    /// Optional mapping from event family to recording bank prefix.
    pub banks: BTreeMap<String, String>,
    /// Per-team radio key to a list of region IDs or a capture point name.
    pub opening: BTreeMap<String, Vec<String>>,
    pub focus_points: BTreeMap<String, String>,
    pub focus_spawns: BTreeMap<String, String>,
    pub dominance: Option<(usize, i32)>,
    pub stages: Vec<Stage>,
    pub items: Vec<String>,
    pub delivery: String,
    pub events: Vec<Report>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub requires: Vec<String>,
    pub order: String,
    pub flag: String,
    pub flag_key: String,
    pub deploy: Option<String>,
    pub lock: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub on: String,
    pub key: String,
    pub topic: String,
    #[serde(default)]
    pub delay: i32,
    #[serde(default)]
    pub urgent: bool,
    pub near: Option<f32>,
    pub point: Option<Vec3>,
    pub requires: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Escort {
    pub team: Side,
    pub start: Vec3,
    #[serde(default)]
    pub yaw: f32,
    /// [length, signed change of yaw in degrees]. Zero turn is a straight.
    pub path: Vec<[f32; 2]>,
    pub units: Vec<Unit>,
    #[serde(default)]
    pub marker: usize,
    /// Inner and outer widths, maximum side and rider heights, and deck offset.
    #[serde(default = "escort_bounds")]
    pub bounds: [f32; 5],
    #[serde(default)]
    pub checkpoints: Vec<f32>,
    /// Committed path distance at which the relay closes for the rest of the round.
    pub relay_end_distance: Option<f32>,
    pub speed: f32,
    pub reverse_speed: f32,
    pub brake: f32,
    #[serde(default)]
    pub capture_ms: i32,
    #[serde(default = "one")]
    pub contributors: usize,
    #[serde(default)]
    pub transmission_ms: i32,
    #[serde(default)]
    pub return_ms: i32,
    #[serde(default)]
    pub countdown_ms: i32,
    #[serde(default)]
    pub warning_ms: i32,
    #[serde(default)]
    pub storm_ms: i32,
    #[serde(default)]
    pub film_ms: i32,
    #[serde(default)]
    pub targets: BTreeMap<String, String>,
    #[serde(default)]
    pub zones: BTreeMap<String, Zone>,
    #[serde(default)]
    pub points: BTreeMap<String, Vec3>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub spawns: Vec<Spawn>,
    #[serde(default)]
    pub speakers: Vec<Speaker>,
    #[serde(default)]
    pub shots: Vec<Shot>,
    #[serde(default)]
    pub approaches: Vec<Approach>,
    #[serde(default)]
    pub lights: Vec<Light>,
    #[serde(default)]
    pub axles: Vec<[f32; 2]>,
    pub receiver_model: Option<String>,
    pub warning_sound: Option<String>,
    pub close_sound: Option<String>,
    pub fog: Option<[f32; 6]>,
    #[serde(default)]
    pub snow: f32,
    #[serde(default)]
    pub seats: Vec<usize>,
    #[serde(default)]
    pub relay_wins_tie: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub target: String,
    pub pivot: f32,
    pub half_length: f32,
    pub door: Option<f32>,
    #[serde(default)]
    pub lamps: Vec<[f32; 5]>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spawn {
    pub name: String,
    pub team: Side,
    pub when: String,
    pub auto_when: Option<String>,
    pub priority: i32,
    pub bot: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Speaker {
    pub target: String,
    pub unit: Option<usize>,
    pub offset: f32,
    pub looping: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shot {
    pub team: Side,
    pub until_ms: i32,
    pub origin: Vec3,
    pub angles: Vec3,
    #[serde(default)]
    pub follow: bool,
    pub after: Option<f32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approach {
    pub goal: String,
    pub points: Vec<Vec3>,
    pub radius: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Light {
    pub target: String,
    pub intensity: f32,
    pub range: f32,
    pub color: Vec3,
}

impl Escort {
    /// Finale span translation, ET pitch and visibility at the given film time.
    /// The first joint fails before the second. Rotate around the office instead
    /// of the brush model origin, which can be far below the deck.
    pub fn falling_span(&self, seconds: f32) -> (Vec3, f32, bool) {
        let t = (seconds - 1.6).clamp(0., 2.2);
        let drop = (400. * t * t).min(1920.);
        let pitch = -18. * t * (1. - (-2. * t).exp());
        let pivot = self.point("alarm");
        let offset = pivot - glam::Quat::from_rotation_y(pitch.to_radians()) * pivot;
        (offset - Vec3::Z * drop, pitch, t < 2.15)
    }

    pub fn zone(&self, key: &str) -> Option<&Zone> {
        self.zones.get(key)
    }
    pub fn inside(&self, key: &str, p: Vec3) -> bool {
        self.zone(key).is_some_and(|z| z.contains(p))
    }
    pub fn point(&self, key: &str) -> Vec3 {
        let zone = match key {
            "sender_goal" | "transmitter" => "sender",
            "receiver_goal" | "desk" => "receiver",
            "capture_goal" => "capture",
            _ => key,
        };
        self.points
            .get(key)
            .copied()
            .or_else(|| self.zone(zone).map(|z| z.centre))
            .unwrap_or_default()
    }
    pub fn target(&self, key: &str) -> &str {
        self.targets.get(key).map_or("", String::as_str)
    }
    pub fn label<'a>(&'a self, key: &'a str) -> &'a str {
        self.labels.get(key).map_or_else(
            || match key {
                "board" => "Board escort",
                "guard_mover" => "Guard escort",
                "reverse" => "Board to reverse",
                "stop" => "Stop escort",
                "retake" => "Retake escort",
                "escort" => "Escort",
                "capture" => "Capture",
                _ => key,
            },
            String::as_str,
        )
    }
    pub fn finish(&self) -> f32 {
        self.path.iter().map(|s| s[0]).sum()
    }
    pub fn checkpoint(&self, d: f32) -> (f32, usize) {
        let i = self.checkpoints.partition_point(|&s| s <= d);
        (i.checked_sub(1).map_or(0., |j| self.checkpoints[j]), i)
    }
    /// Positive distance follows local -X. Extend both end tangents for trailing
    /// units and cinematic run-out. Integrate each circular segment by arc length.
    pub fn pose(&self, mut d: f32) -> (Vec3, f32) {
        let mut p = self.start;
        let mut yaw = self.yaw;
        for &[len, turn] in &self.path {
            if d <= 0. {
                break;
            }
            let step = d.min(len);
            let a = yaw.to_radians();
            let angle = turn.to_radians() * step / len;
            let half = angle * 0.5;
            let chord = if half.abs() < 1e-6 {
                step
            } else {
                step * half.sin() / half
            };
            let (s, c) = (a + half).sin_cos();
            p -= Vec3::new(c, s, 0.) * chord;
            yaw += turn * step / len;
            d -= step;
        }
        let (s, c) = yaw.to_radians().sin_cos();
        (p - Vec3::new(c, s, 0.) * d, yaw)
    }
}

fn escort_bounds() -> [f32; 5] {
    [72., 208., 80., 236., 16.]
}
fn one() -> usize {
    1
}
fn id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}
fn point(p: Vec3) -> bool {
    p.is_finite() && p.abs().max_element() <= crate::EGW_HARD_COORD_BOUND
}
fn valid_zone(z: &Zone) -> bool {
    point(z.centre) && point(z.half) && z.half.min_element() > 0.
}
fn asset(s: &str) -> bool {
    s.len() <= 128 && !s.contains("..") && s.split('/').all(id)
}

impl Definition {
    pub fn load(map: &crate::EgwManifest) -> Option<Arc<Self>> {
        let text = map.scenario.as_deref().or_else(|| {
            (map.version == crate::EGW_FORMAT_VERSION)
                .then(|| legacy_source(&map.name))
                .flatten()
        })?;
        Self::parse(text)
            .and_then(|mut d| {
                d.legacy = map.scenario.is_none();
                if d.legacy
                    && let Some(cfg) = &mut d.escort
                {
                    let ents =
                        crate::parse_entities(&map.entity_string).map_err(|e| e.to_string())?;
                    cfg.spawns
                        .retain(|s| ents.iter().any(|v| v.get("description") == Some(&s.name)));
                    d.check_bindings(&map.entity_string)?;
                }
                Ok(Arc::new(d))
            })
            .map_err(|e| tracing::warn!(%e,"invalid world scenario"))
            .ok()
    }
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES {
            return Err("scenario exceeds 128 KiB".into());
        }
        let mut def: Self = toml::from_str(text).map_err(|e| format!("scenario: {e}"))?;
        def.digest = text.bytes().fold(0x811c9dc5_u32, |v, b| {
            (v ^ u32::from(b)).wrapping_mul(0x01000193)
        });
        if def.version != 1
            || def.hold.len() > 12
            || def.zones.len() > 64
            || def.cue.len() > 64
            || def.radio.events.len() > 128
            || def.radio.stages.len() > 16
            || def.radio.items.len() > 32
            || def.radio.sectors.len() > 128
            || def.radio.sites.len() > 128
        {
            return Err("unsupported scenario version or budget exceeded".into());
        }
        if def.zones.iter().any(|(k, z)| !id(k) || !valid_zone(z)) {
            return Err("invalid scenario zone".into());
        }
        let mut seen = BTreeSet::new();
        for h in &def.hold {
            if !id(&h.id)
                || !def.zones.contains_key(&h.zone)
                || !(1..=3_600_000).contains(&h.duration_ms)
                || !(1..=128).contains(&h.max_contributors)
                || h.hud_label.is_empty()
                || h.hud_label.len() > 64
                || h.on_complete_target.as_deref().is_some_and(|v| !id(v))
                || h.requires.as_ref().is_some_and(|r| !seen.contains(r))
                || !seen.insert(h.id.clone())
            {
                return Err(format!(
                    "invalid hold {} (check zone, duration, unique id and earlier prerequisite)",
                    h.id
                ));
            }
        }
        for c in &def.cue {
            if !asset(&c.sound)
                || !c.sound.starts_with("sound/")
                || !c.sound.ends_with(".wav")
                || !c
                    .on
                    .strip_suffix(".completed")
                    .is_some_and(|v| seen.contains(v))
            {
                return Err(format!("invalid scenario cue {}", c.on));
            }
        }
        if def
            .radio
            .banks
            .iter()
            .any(|(family, prefix)| !id(family) || !id(prefix))
        {
            return Err("invalid radio bank".into());
        }
        if def.radio.escort && def.escort.is_none() {
            return Err("escort radio needs an escort".into());
        }
        if def
            .radio
            .opening
            .values()
            .any(|v| v.len() > 128 || v.iter().any(|id| !def.radio.sectors.contains_key(id)))
            || def.radio.focus_spawns.values().any(|name| {
                !def.escort
                    .as_ref()
                    .is_some_and(|e| e.spawns.iter().any(|s| &s.name == name))
            })
        {
            return Err("radio highlight references missing region or spawn".into());
        }
        if def.radio.clips.len() > 1024
            || def.radio.clips.iter().any(|(k, (path, ms))| {
                !id(k)
                    || !asset(path)
                    || !path.starts_with("sound/")
                    || !path.ends_with(".ogg") && !path.ends_with(".wav")
                    || !(1..=60000).contains(ms)
            })
        {
            return Err("invalid radio clip".into());
        }
        if def.radio.stages.iter().any(|s| {
            s.requires.is_empty()
                || s.requires.len() > 64
                || s.requires.iter().any(|k| !id(k))
                || !id(&s.order)
        }) || def.radio.items.iter().any(|k| !id(k))
            || (!def.radio.items.is_empty() && !id(&def.radio.delivery))
            || def.radio.aliases.iter().any(|(k, v)| !id(k) || !id(v))
        {
            return Err("invalid radio stage, item or alias".into());
        }
        for e in &def.radio.events {
            if !id(&e.on)
                || e.requires.as_ref().is_some_and(|v| !id(v))
                || !(0..=60000).contains(&e.delay)
                || !id(&e.key)
                || !id(&e.topic)
                || e.near.is_some_and(|v| !(1.0..=65536.).contains(&v))
                || e.point.is_some_and(|p| !point(p))
            {
                return Err("invalid radio event".into());
            }
        }
        if let Some(e) = &def.escort {
            e.validate()?;
            if def.hold.iter().any(|h| h.win) {
                return Err("escort and hold cannot both own victory".into());
            }
        }
        Ok(def)
    }

    pub fn owns_victory(&self) -> bool {
        self.escort.is_some() || self.hold.iter().any(|h| h.win)
    }
    pub fn check_bindings(&self, entities: &str) -> Result<(), String> {
        self.validate_world(entities, crate::MAX_EGW_INLINE_MODELS)
    }
    pub(crate) fn validate_world(&self, entities: &str, model_count: usize) -> Result<(), String> {
        let ents = crate::parse_entities(entities).map_err(|e| e.to_string())?;
        if self.owns_victory()
            && ents.iter().any(|e| {
                e.classname() == Some("worldspawn")
                    && e.get("egw_win_objectives")
                        .is_some_and(|s| !s.trim().is_empty())
            })
        {
            return Err("scenario and egw_win_objectives cannot both decide victory".into());
        }
        let named = |name: &str| {
            ents.iter().any(|e| {
                e.get("targetname")
                    .is_some_and(|v| v.eq_ignore_ascii_case(name))
            })
        };
        for h in &self.hold {
            if let Some(target) = &h.on_complete_target
                && !named(target)
            {
                return Err(format!("hold {} references missing target {target}", h.id));
            }
        }
        if let Some(e) = &self.escort {
            let mut models = BTreeSet::new();
            if !self.legacy {
                for target in e
                    .targets
                    .values()
                    .chain(e.speakers.iter().map(|s| &s.target))
                    .chain(e.lights.iter().map(|l| &l.target))
                {
                    if !named(target) {
                        return Err(format!("missing escort target {target}"));
                    }
                }
            }
            for u in &e.units {
                let mut found = ents.iter().filter(|v| {
                    v.get("targetname") == Some(&u.target) && v.classname() == Some("func_door")
                });
                let expected = e.pose(-u.pivot).0;
                if !found
                    .next()
                    .filter(|v| {
                        v.inline_model_index()
                            .is_some_and(|i| (1..=model_count).contains(&i) && models.insert(i))
                    })
                    .and_then(|v| v.origin())
                    .is_some_and(|p| p.distance(expected) <= 1.)
                    || found.next().is_some()
                {
                    return Err(format!(
                        "escort requires unique func_door {} at {expected}",
                        u.target
                    ));
                }
            }
            for s in &e.spawns {
                let mut anchors = ents
                    .iter()
                    .filter(|v| {
                        v.classname()
                            .is_some_and(|c| c.eq_ignore_ascii_case("team_WOLF_objective"))
                    })
                    .take(16)
                    .filter(|v| v.get("description") == Some(&s.name));
                let expected = match s.team {
                    Side::Axis => 1,
                    Side::Allies => 2,
                };
                if !anchors.next().is_some_and(|v| {
                    v.origin().is_some_and(point)
                        && v.get("spawnflags")
                            .and_then(|f| f.parse::<u32>().ok())
                            .is_none_or(|f| f & 3 == 0 || f & expected != 0)
                }) || anchors.next().is_some()
                {
                    return Err(format!(
                        "missing, duplicate or mismatched spawn anchor {}",
                        s.name
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Escort {
    fn validate(&self) -> Result<(), String> {
        let [inner, outer, side, top, deck] = self.bounds;
        if self.bounds.iter().any(|v| !(0.0..=4096.).contains(v))
            || inner < 16.
            || outer <= inner
            || top < side
            || deck + 24. > top
        {
            return Err("invalid escort bounds".into());
        }
        let valid_when = |expr: &str| {
            expr.len() <= 256
                && expr.split('|').all(|branch| {
                    !branch.trim().is_empty()
                        && branch.split_ascii_whitespace().all(|term| {
                            let flag = term.strip_prefix('!').unwrap_or(term);
                            matches!(
                                flag,
                                "always"
                                    | "captured"
                                    | "outpost"
                                    | "sent"
                                    | "relay"
                                    | "countdown"
                                    | "relay_closed"
                            ) || flag
                                .strip_prefix("checkpoint")
                                .and_then(|v| v.parse::<usize>().ok())
                                .is_some_and(|i| (1..=self.checkpoints.len()).contains(&i))
                        })
                })
        };
        let mut spawns = BTreeSet::new();
        for s in &self.spawns {
            if s.name.is_empty()
                || !spawns.insert(&s.name)
                || !valid_when(&s.when)
                || s.auto_when.as_ref().is_some_and(|expr| !valid_when(expr))
                || !matches!(s.bot.as_deref(), None | Some("intercept" | "defend"))
            {
                return Err(format!(
                    "invalid spawn or activation condition for {}",
                    s.name
                ));
            }
        }
        if self.zone("sender").is_some() != self.zone("receiver").is_some()
            || self.zone("sender").is_some()
                && (self.transmission_ms == 0 || self.return_ms == 0 || self.countdown_ms == 0)
        {
            return Err("relay needs paired sender and receiver zones and positive timers".into());
        }
        let times = [
            self.capture_ms,
            self.transmission_ms,
            self.return_ms,
            self.countdown_ms,
            self.warning_ms,
            self.storm_ms,
            self.film_ms,
        ];
        if !point(self.start)
            || !self.yaw.is_finite()
            || self.yaw.abs() > 360.
            || self.units.is_empty()
            || self.units.len() > 16
            || self.marker >= self.units.len()
            || self.path.is_empty()
            || self.path.len() > 64
            || self.spawns.len() > 16
            || self.checkpoints.len() > 16
            || self.approaches.len() > 64
            || self.targets.len() > 64
            || self.points.len() > 128
            || self.zones.len() > 64
            || self
                .approaches
                .iter()
                .any(|p| p.goal != "exit" && !self.zones.contains_key(&p.goal))
            || self.lights.len() > 64
            || self.shots.len() > 32
            || self.axles.len() > 32
            || self.speakers.len() > 64
            || self.seats.len() > 64
            || self.seats.iter().any(|i| *i >= self.units.len())
            || !(1..=128).contains(&self.contributors)
            || times.iter().any(|v| !(0..=3_600_000).contains(v))
            || ![self.speed, self.reverse_speed, self.brake]
                .iter()
                .all(|&v| (0.01..=4096.).contains(&v))
            || !(0.0..=8.).contains(&self.snow)
            || self.path.iter().any(|[len, turn]| {
                !(0.1..=131072.).contains(len) || !(-360.0..=360.).contains(turn)
            })
            || self.finish() > 524288.
            || self.capture_ms > 0 && !self.zones.contains_key("capture")
            || self.zones.values().any(|z| !valid_zone(z))
            || self.points.values().any(|&v| !point(v))
            || self.labels.iter().any(|(k, v)| {
                k.starts_with("brief_")
                    && (!asset(v) || !v.starts_with("sound/") || !v.ends_with(".wav"))
            })
            || self.targets.values().any(|v| !id(v))
            || self.labels.values().any(|v| v.len() > 128)
            || self
                .checkpoints
                .iter()
                .any(|&v| !(0.1..self.finish()).contains(&v))
            || self.relay_end_distance.is_some_and(|d| {
                self.zone("sender").is_none() || !(0.1..self.finish()).contains(&d)
            })
            || self.checkpoints.windows(2).any(|w| w[0] >= w[1])
            || self.shots.iter().any(|v| {
                !point(v.origin) || !point(v.angles) || v.after.is_some_and(|d| !d.is_finite())
            })
            || self.approaches.iter().any(|v| {
                !(2..=32).contains(&v.points.len())
                    || v.points.iter().any(|&p| !point(p))
                    || !(1.0..=8192.).contains(&v.radius)
            })
            || self.lights.iter().any(|l| {
                !id(&l.target)
                    || !point(l.color)
                    || l.color.min_element() < 0.
                    || l.color.max_element() > 1.
                    || !(0.0..=1e8).contains(&l.intensity)
                    || !(0.0..=2048.).contains(&l.range)
            })
            || self
                .axles
                .iter()
                .any(|[x, r]| !(-4096.0..=4096.).contains(x) || !(1.0..=512.).contains(r))
            || self.fog.is_some_and(|f| {
                !(0.0..f[1]).contains(&f[0])
                    || !(0.0..=65536.).contains(&f[1])
                    || f[2..].iter().any(|v| !(0.0..=1.).contains(v))
            })
            || self.speakers.iter().any(|s| {
                !id(&s.target)
                    || !matches!(s.looping.as_str(), "always" | "moving" | "linked")
                    || s.unit.is_some_and(|i| i >= self.units.len())
                    || !(-4096.0..=4096.).contains(&s.offset)
            })
            || self.spawns.iter().any(|s| {
                s.name.len() > 48
                    || s.name.contains(['\\', '"', ';', '%'])
                    || s.name.chars().any(char::is_control)
            })
            || [&self.receiver_model, &self.warning_sound, &self.close_sound]
                .iter()
                .any(|v| v.as_ref().is_some_and(|p| !asset(p)))
        {
            return Err("invalid escort bindings, geometry or timing".into());
        }
        let mut names = BTreeSet::new();
        for u in &self.units {
            if !id(&u.target)
                || !names.insert(&u.target)
                || !(0.0..=32768.).contains(&u.pivot)
                || !(1.0..=4096.).contains(&u.half_length)
                || u.door.is_some_and(|d| !(0.0..=u.half_length).contains(&d))
                || u.lamps.len() > 16
                || u.lamps.iter().any(|l| {
                    !l.iter().all(|n| n.is_finite())
                        || !(0.0..=1e8).contains(&l[3])
                        || !(0.0..=2048.).contains(&l[4])
                })
            {
                return Err(format!("invalid escort unit {}", u.target));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_scenarios_parse_as_pack_data() {
        for source in [
            include_str!("../../../maps/norddal/scenario.toml"),
            include_str!("../../../maps/ironvalley/scenario.toml"),
            include_str!("../../../maps/dublonisland/scenario.toml"),
        ] {
            assert!(!Definition::parse(source).unwrap().legacy);
        }
    }

    #[test]
    fn standalone_escort_binds_by_target_and_checks_origin() {
        let text = r#"
version=1
[escort]
team="allies"
start=[400.0,0.0,0.0]
path=[[800.0,0.0],[100.0,90.0]]
speed=50.0
reverse_speed=25.0
brake=100.0
[[escort.units]]
target="wagon"
pivot=50.0
half_length=50.0
"#;
        let def = Definition::parse(text).unwrap();
        let entities =
            r#"{ "classname" "func_door" "model" "*1" "targetname" "wagon" "origin" "450 0 0" }"#;
        def.check_bindings(entities).unwrap();
        assert!(def.check_bindings(&entities.replace("450", "475")).is_err());
        assert!(def.check_bindings(&entities.repeat(2)).is_err());
        assert!(Definition::parse(&text.replace("800.0", "nan")).is_err());
        assert!(Definition::parse(&text.replace("team=", "marker=1\nteam=")).is_err());
    }

    #[test]
    fn holds_reject_missing_zones_cycles_and_unsafe_paths() {
        let text = include_str!("../../../docs/modding/examples/hold.toml");
        let def = Definition::parse(text).unwrap();
        assert_eq!(def.hold.len(), 2);
        assert!(
            Definition::parse(&text.replace("requires = \"square\"", "requires = \"tower\""))
                .is_err()
        );
        assert!(
            Definition::parse(&text.replace("zone = \"courtyard\"", "zone = \"missing\"")).is_err()
        );
        assert!(
            Definition::parse(&format!(
                "{text}\n[[cue]]\non='tower.completed'\nteam='axis'\nsound='sound/../bad.wav'"
            ))
            .is_err()
        );
        assert!(Definition::parse(&" ".repeat(MAX_BYTES + 1)).is_err());
    }
}
