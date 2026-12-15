//! Team radio for native maps. Only locally defined identifiers can address the sound bank.
mod escort;
mod highlights;
mod sites;
mod stages;
mod territory;
#[cfg(test)]
mod tests;

use etgold_cgame::{CGameState, GameStateKind, Team};
use glam::Vec3;

use highlights::Focus;
pub(crate) use highlights::Marker;

use super::PlaySoundEvent;
use super::announcer::{AnnouncerCue, AnnouncerInput};
use crate::bridge::ClientGameSession;
use etgold_bsp::scenario::Definition;
use std::sync::Arc;

struct Clip {
    key: &'static str,
    path: &'static str,
    data: &'static [u8],
    duration: i32,
}

macro_rules! clip {
    ($key:literal, $ms:literal) => {
        Clip {
            key: $key,
            path: concat!("sound/etgold/hq/", $key, ".ogg"),
            data: include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/sounds/hq/",
                $key,
                ".ogg"
            )),
            duration: $ms,
        }
    };
}

static BANK: &[Clip] = include!("../../../assets/sounds/hq/index.in");

fn lookup(key: &str) -> Option<&'static Clip> {
    let index = BANK.binary_search_by_key(&key, |c| c.key).ok()?;
    let clip = &BANK[index];
    clip.data.starts_with(b"OggS").then_some(clip)
}

pub(super) fn bytes(path: &str) -> Option<&'static [u8]> {
    let key = path
        .strip_prefix("sound/etgold/hq/")?
        .strip_suffix(".ogg")?;
    Some(lookup(key)?.data)
}

fn profile(st: &CGameState) -> Option<&Arc<Definition>> {
    let d = st.scenario.as_ref()?;
    let r = &d.radio;
    ((available() || !r.clips.is_empty())
        && ((r.escort && st.scenario_view()?.1.escort.is_some())
            || !r.sectors.is_empty() && st.territory.is_active()
            || (!r.stages.is_empty() || !r.sites.is_empty() || !r.events.is_empty())
                && st
                    .objective_cs
                    .oid_info
                    .values()
                    .any(|o| o.native_id.is_some())))
    .then_some(d)
}

// Leave the classic scripts (including class requests) and the HUD feed alone elsewhere.
pub(crate) fn replaces(st: &CGameState, play: &PlaySoundEvent) -> bool {
    let (PlaySoundEvent::Global { path, .. } | PlaySoundEvent::Entity { path, .. }) = play else {
        return false;
    };
    let Some(script) = path
        .strip_prefix("axis_hq_")
        .or_else(|| path.strip_prefix("allies_hq_"))
    else {
        return false;
    };
    if profile(st).is_none() {
        return false;
    }
    matches!(script, "5minutes" | "2minutes" | "30seconds")
        || script.starts_with("objective_")
        || (st
            .objective_cs
            .oid_info
            .values()
            .any(|o| o.native_id.is_some())
            && ["dynamite_", "const_", "compost_"]
                .iter()
                .any(|s| script.starts_with(s)))
}

fn available() -> bool {
    // LFS pointer-only checkouts can still run the original announcer.
    lookup("a_s_five").is_some() && lookup("x_s_five").is_some()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Local,
    Order,
    Report,
    Major,
    Urgent,
    Hazard,
    Result,
}

pub(crate) struct Call {
    focus: Focus,
    topic: String,
    /// Logical event before any substitution. Highlighting must survive a clip override.
    event: String,
    path: String,
    duration: i32,
    due: i32,
    priority: Priority,
}

#[derive(Default)]
struct Radio {
    def: Option<Arc<Definition>>,
    pending: Vec<Call>,
    busy_until: i32,
    current: Option<Call>,
    now: i32,
    side: Option<Team>,
}

const RADIO_GAP_MS: i32 = 180;

impl Radio {
    fn on_air(&self) -> Option<&Call> {
        self.current
            .as_ref()
            .filter(|_| self.now < self.busy_until.saturating_sub(RADIO_GAP_MS))
    }

    fn cancel(&mut self, topic: &str) {
        self.pending.retain(|c| c.topic != topic);
    }

    fn say(&mut self, topic: &str, key: &str, priority: Priority) {
        self.after(topic, key, priority, 0);
    }

    fn after(&mut self, topic: &str, key: &str, priority: Priority, delay: i32) {
        self.after_at(Focus::Auto, topic, key, priority, delay);
    }

    fn say_at(&mut self, focus: Focus, topic: &str, key: &str, priority: Priority) {
        self.after_at(focus, topic, key, priority, 0);
    }

    fn after_at(&mut self, focus: Focus, topic: &str, key: &str, priority: Priority, delay: i32) {
        let side = if self.side == Some(Team::Axis) {
            "x"
        } else {
            "a"
        };
        let config = self.def.as_ref().map(|d| &d.radio);
        let event = format!("{side}_{key}");
        let key = if let Some(alias) = config.and_then(|r| r.aliases.get(key)) {
            format!("{side}_{alias}")
        } else if let Some((family, suffix)) = key.split_once('_')
            && let Some(bank) = config.and_then(|r| r.banks.get(family))
        {
            format!("{side}_{bank}_{suffix}")
        } else {
            event.clone()
        };
        let (path, duration) = if let Some(clip) = config.and_then(|r| r.clips.get(&key)) {
            clip.clone()
        } else if let Some(c) = lookup(&key) {
            (c.path.to_owned(), c.duration)
        } else {
            return;
        };
        self.cancel(topic);
        if priority == Priority::Result {
            self.pending.clear();
        }
        self.pending.push(Call {
            focus,
            topic: topic.to_owned(),
            event,
            path,
            duration,
            priority,
            due: self.now.saturating_add(delay),
        });
        if self.pending.len() > 8
            && let Some((index, _)) = self
                .pending
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.priority)
        {
            self.pending.remove(index);
        }
    }

    fn play(&mut self) -> Option<AnnouncerCue> {
        self.pending.retain(|c| {
            let lifetime = match c.priority {
                Priority::Local => 2200,
                Priority::Order => 5500,
                _ => 7500,
            };
            self.now.saturating_sub(c.due) <= lifetime
        });
        let (index, call) = self
            .pending
            .iter()
            .enumerate()
            .filter(|(_, c)| c.due <= self.now)
            .max_by_key(|(_, c)| (c.priority, std::cmp::Reverse(c.due)))?;
        let interrupt = call.priority == Priority::Result
            || (call.priority >= Priority::Urgent
                && self.current.as_ref().map(|c| c.priority) < Some(call.priority));
        if self.now < self.busy_until && !interrupt {
            return None;
        }
        let call = self.pending.remove(index);
        self.busy_until = self.now.saturating_add(call.duration + RADIO_GAP_MS);
        let cue = AnnouncerCue::Objective(call.path.clone());
        self.current = Some(call);
        Some(cue)
    }
}

struct Listener {
    team: Team,
    origin: Option<Vec3>,
    spawn: bool,
    first: bool,
    client: i32,
}

impl Listener {
    fn near(&self, pos: Vec3, range: f32) -> bool {
        self.origin
            .is_some_and(|p| p.distance_squared(pos) < range * range)
    }
}

#[derive(Default)]
pub(super) struct Director {
    round: Option<(u32, i32, Team)>,
    spawn: Option<i16>,
    ended: bool,
    remaining: Option<i32>,
    radio: Radio,
    stages: stages::Stages,
    territory: territory::Territory,
    escort: escort::Escort,
    sites: sites::Sites,
}

impl Director {
    pub(super) fn on_air(&self) -> Option<&Call> {
        self.radio.on_air()
    }

    /// Outer option indicates whether this map supplies native radio.
    pub(super) fn step(
        &mut self,
        session: &ClientGameSession,
        input: &AnnouncerInput,
    ) -> Option<Option<AnnouncerCue>> {
        use etgold_cgame::bg_public::PERS_SPAWN_COUNT;
        use etgold_physics::pmove::STAT_HEALTH;
        let st = &session.cgame.state;
        let Some(def) = profile(st) else {
            if self.round.is_some() {
                *self = Self::default();
            }
            return None;
        };
        let team = input.local_team;
        let now = input.cg_time_ms;
        let round = (def.digest, input.level_start_ms, team);
        if self.round != Some(round) || now < self.radio.now {
            *self = Self::default();
        }
        if !input.announcer
            || !matches!(team, Team::Axis | Team::Allies)
            || !matches!(
                input.game_state,
                GameStateKind::Playing | GameStateKind::Intermission
            )
        {
            if self.round.is_some() {
                *self = Self::default();
            }
            return Some(None);
        }
        let initial = self.round.replace(round).is_none();
        let radio = &mut self.radio;
        radio.def = Some(def.clone());
        radio.now = now;
        radio.side = Some(team);
        if self.ended {
            return Some(None);
        }
        // Native maps seed CS_MULTI_MAPWINNER with the defender at round start.
        // It is a provisional time-limit result until intermission actually begins.
        if input.game_state == GameStateKind::Intermission {
            self.ended = true;
            if initial {
                return Some(None);
            }
            let winner = if st.territory.is_active() {
                st.territory
                    .map_overlay_ref()
                    .winner
                    .or(st.match_info.winner)
            } else {
                st.match_info.winner
            };
            let key = match winner {
                _ if st.territory.is_active() => territory::result(st, winner, team),
                Some(Team::Axis) if def.radio.aliases.contains_key("axis_win") => "axis_win",
                Some(Team::Allies) if def.radio.aliases.contains_key("allies_win") => "allies_win",
                None | Some(Team::Free | Team::Spectator) => "s_draw",
                Some(t) if t == team => "s_win",
                _ => "s_loss",
            };
            radio.say("result", key, Priority::Result);
            return Some(radio.play());
        }
        let client = st.local_client_num;
        let alive = session
            .cgame
            .interpolator
            .snap()
            .map(|s| &s.player_state)
            .filter(|ps| ps.client_num == client && ps.stats[STAT_HEALTH] > 0);
        let mut listener = Listener {
            team,
            origin: alive.map(|ps| ps.origin),
            spawn: false,
            first: false,
            client,
        };
        if let Some(ps) = alive {
            let count = ps.persistant[PERS_SPAWN_COUNT];
            listener.first = self.spawn.is_none();
            listener.spawn = self.spawn.replace(count) != Some(count);
        } else {
            radio.cancel("order");
            radio.cancel("task");
            radio.cancel("rules");
            radio.pending.retain(|c| c.priority != Priority::Local);
        }

        if st.match_info.time_limit_min > 0.0 {
            let left = ((st.match_info.time_limit_min * 60_000.) as i32)
                .saturating_sub(now.saturating_sub(input.level_start_ms));
            if let Some(prev) = self.remaining.replace(left) {
                for (threshold, key) in [
                    (300_000, "s_five"),
                    (120_000, "s_two"),
                    (30_000, "s_thirty"),
                ] {
                    if prev > threshold && left <= threshold && left > 0 {
                        radio.say("clock", key, Priority::Report);
                    }
                }
            }
        }
        if !def.radio.stages.is_empty() || !def.radio.events.is_empty() {
            self.stages.step(st, &listener, radio);
        }
        if !def.radio.sectors.is_empty() && st.territory.is_active() {
            self.territory.step(st, &listener, radio);
        }
        if def.radio.escort {
            self.ended = self.escort.step(st, &listener, radio);
        }
        if !def.radio.sites.is_empty() {
            self.sites.step(st, &listener, radio);
        }
        Some(radio.play())
    }
}
