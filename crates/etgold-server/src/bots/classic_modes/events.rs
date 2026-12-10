//! Authoritative Classic Bot Trigger & Event Bus matching Omni-Bot's `OnTrigger` model.
//!
//! Taps `G_SEND_SERVER_COMMAND` (`cpm`, `cp`, `bp`, `wm_announce`, `chat`, `tchat`, `vchat`,
//! `vtchat`, `cs`) and live `PlayerState` vital transitions into a bounded ring queue of typed
//! [`BotTriggerEvent`]s so bots and `ClassicMapGoals` react within 1 tick to map script
//! announcements, objective changes, flag events, player deaths/revives, and human voice/chat
//! requests without reading mod-private `qagame` internals.

use std::collections::{HashMap, VecDeque};

use etgold_cvar::{CmdArgs, strip_colors};
use glam::Vec3;

use crate::bots::path::BotTeam;
use crate::bots::runtime::BotPlayerObservation;

/// Hard upper bound on queued trigger events so adversarial or verbose map scripts never OOM.
pub const MAX_BOT_TRIGGER_EVENTS: usize = 256;

/// Source server command channel for an observed [`BotTriggerEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerCommandChannel {
    Cpm,
    Cp,
    Bp,
    WmAnnounce,
    Chat,
    TeamChat,
    VoiceChat,
    VoiceTeamChat,
    Configstring,
}

/// Typed gameplay event emitted by [`BotTriggerBus`] (equivalent to Omni-Bot's `OnTrigger`).
#[derive(Debug, Clone, PartialEq)]
pub enum BotTriggerEvent {
    /// Raw map script or game announcement (`cpm`, `cp`, `bp`, `wm_announce`).
    ObjectiveAnnouncement {
        channel: ServerCommandChannel,
        raw_text: String,
        clean_text: String,
        level_time_ms: i32,
    },
    /// Dynamite planted near an objective.
    DynamitePlanted {
        target_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Dynamite defused / disarmed.
    DynamiteDefused {
        target_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Destructible map objective blown / breached.
    ObjectiveDestroyed {
        target_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Constructible objective built or repaired (bridge, barrier, command post, ramp, MG nest).
    ConstructibleBuilt {
        target_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Constructible objective destroyed / blown.
    ConstructibleDestroyed {
        target_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Carryable objective (gold, documents, radar parts, keycard) stolen from home stand.
    FlagStolen {
        item_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Carryable objective dropped by carrier.
    FlagDropped {
        item_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Carryable objective returned to home stand.
    FlagReturned {
        item_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Carryable objective secured / delivered / transmitted.
    FlagCaptured {
        item_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Forward spawn checkpoint captured / reclaimed.
    CheckpointCaptured {
        target_text: String,
        team: Option<BotTeam>,
        level_time_ms: i32,
    },
    /// Escort vehicle (`script_mover` tank/truck/train) damaged/immobilized.
    MoverDamaged {
        target_text: String,
        level_time_ms: i32,
    },
    /// Escort vehicle (`script_mover` tank/truck/train) repaired.
    MoverRepaired {
        target_text: String,
        level_time_ms: i32,
    },
    /// Player transitioned from alive to wounded or limbo/dead.
    PlayerDied {
        slot_idx: usize,
        team: BotTeam,
        origin: Vec3,
        level_time_ms: i32,
    },
    /// Player transitioned from wounded back to alive (revived by a Medic).
    PlayerRevived {
        slot_idx: usize,
        team: BotTeam,
        origin: Vec3,
        level_time_ms: i32,
    },
    /// Player transitioned from limbo/dead to alive (fresh spawn wave).
    PlayerSpawned {
        slot_idx: usize,
        team: BotTeam,
        origin: Vec3,
        level_time_ms: i32,
    },
    /// Human chat or voice macro command observed via `chat`/`tchat`/`vchat`/`vtchat`.
    HumanChatRequest {
        sender_slot: Option<usize>,
        team: Option<BotTeam>,
        is_voice: bool,
        text: String,
        level_time_ms: i32,
    },
    /// Runtime configstring update emitted via `cs <idx> "<val>"`.
    ConfigstringUpdated {
        index: u16,
        value: String,
        level_time_ms: i32,
    },
}

/// Bounded ring queue collecting structured [`BotTriggerEvent`]s from `qagame` server commands,
/// configstring transitions, and `PlayerState` vital transitions.
#[derive(Debug, Clone)]
pub struct BotTriggerBus {
    events: VecDeque<BotTriggerEvent>,
    max_events: usize,
    last_ingested_cmd: Option<(i32, String)>,
    prev_vitals: HashMap<usize, (bool, bool, bool)>,
}

impl Default for BotTriggerBus {
    fn default() -> Self {
        Self::new(MAX_BOT_TRIGGER_EVENTS)
    }
}

impl BotTriggerBus {
    /// Create a bounded [`BotTriggerBus`] retaining at most `max_events` events.
    #[must_use]
    pub fn new(max_events: usize) -> Self {
        let cap = max_events.max(1);
        Self {
            events: VecDeque::with_capacity(cap.min(64)),
            max_events: cap,
            last_ingested_cmd: None,
            prev_vitals: HashMap::new(),
        }
    }

    /// Push a single [`BotTriggerEvent`], dropping the oldest entry if the queue is at capacity.
    pub fn push(&mut self, event: BotTriggerEvent) {
        if self.events.len() >= self.max_events {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// Parse and enqueue structured events from a `G_SEND_SERVER_COMMAND` string.
    ///
    /// Deduplicates identical per-client fan-out commands (`tchat` / `vtchat` sent in a loop to
    /// every teammate at the same `level_time_ms`).
    pub fn ingest_server_command(&mut self, raw_cmd: &str, level_time_ms: i32) {
        let trimmed = raw_cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some((prev_time, ref prev_text)) = self.last_ingested_cmd
            && prev_time == level_time_ms
            && prev_text == trimmed
        {
            return;
        }
        self.last_ingested_cmd = Some((level_time_ms, trimmed.to_owned()));
        for ev in parse_server_command_to_triggers(trimmed, level_time_ms) {
            self.push(ev);
        }
    }

    /// Detect `PlayerDied`, `PlayerRevived`, and `PlayerSpawned` transitions across live players.
    pub fn observe_player_transitions(
        &mut self,
        players: &[BotPlayerObservation],
        level_time_ms: i32,
    ) {
        let mut seen = Vec::with_capacity(players.len());
        for p in players {
            seen.push(p.slot_idx);
            let cur = (p.alive, p.wounded, p.limbo);
            if let Some(&(was_alive, was_wounded, was_limbo)) = self.prev_vitals.get(&p.slot_idx) {
                if was_alive && !p.alive {
                    self.push(BotTriggerEvent::PlayerDied {
                        slot_idx: p.slot_idx,
                        team: p.team,
                        origin: p.origin,
                        level_time_ms,
                    });
                } else if !was_alive && p.alive {
                    if was_wounded && !was_limbo {
                        self.push(BotTriggerEvent::PlayerRevived {
                            slot_idx: p.slot_idx,
                            team: p.team,
                            origin: p.origin,
                            level_time_ms,
                        });
                    } else {
                        self.push(BotTriggerEvent::PlayerSpawned {
                            slot_idx: p.slot_idx,
                            team: p.team,
                            origin: p.origin,
                            level_time_ms,
                        });
                    }
                }
            }
            self.prev_vitals.insert(p.slot_idx, cur);
        }
        self.prev_vitals.retain(|slot, _| seen.contains(slot));
    }

    /// Read-only view of currently queued events (oldest first).
    #[inline]
    #[must_use]
    pub const fn events(&self) -> &VecDeque<BotTriggerEvent> {
        &self.events
    }

    /// Drain all queued events in FIFO order.
    pub fn drain_events(&mut self) -> Vec<BotTriggerEvent> {
        self.events.drain(..).collect()
    }

    /// Clear all queued events and cached player vital snapshots.
    pub fn clear(&mut self) {
        self.events.clear();
        self.last_ingested_cmd = None;
        self.prev_vitals.clear();
    }
}

/// Parse one `G_SEND_SERVER_COMMAND` string into zero or more structured [`BotTriggerEvent`]s.
#[must_use]
pub fn parse_server_command_to_triggers(raw_cmd: &str, level_time_ms: i32) -> Vec<BotTriggerEvent> {
    let args = CmdArgs::tokenize(raw_cmd);
    if args.argc() == 0 {
        return Vec::new();
    }
    let op = args.argv(0);
    let mut out = Vec::new();

    if op.eq_ignore_ascii_case("cpm")
        || op.eq_ignore_ascii_case("cp")
        || op.eq_ignore_ascii_case("bp")
        || op.eq_ignore_ascii_case("wm_announce")
        || op.eq_ignore_ascii_case("wm_announce_icon")
    {
        let channel = if op.eq_ignore_ascii_case("cpm") {
            ServerCommandChannel::Cpm
        } else if op.eq_ignore_ascii_case("cp") {
            ServerCommandChannel::Cp
        } else if op.eq_ignore_ascii_case("bp") {
            ServerCommandChannel::Bp
        } else {
            ServerCommandChannel::WmAnnounce
        };
        let raw_text = if op.eq_ignore_ascii_case("wm_announce_icon") {
            if args.argc() >= 3 {
                args.args_from(2)
            } else {
                String::new()
            }
        } else if args.argc() >= 2 {
            args.args_from(1)
        } else {
            String::new()
        };
        let raw_trimmed = raw_text.trim().trim_matches('"').trim();
        if raw_trimmed.is_empty() {
            return out;
        }
        let clean_text = strip_colors(raw_trimmed).trim().to_owned();
        out.push(BotTriggerEvent::ObjectiveAnnouncement {
            channel,
            raw_text: raw_trimmed.to_owned(),
            clean_text: clean_text.clone(),
            level_time_ms,
        });
        if let Some(semantic) = classify_announcement_trigger(&clean_text, level_time_ms) {
            out.push(semantic);
        }
        return out;
    }

    if op.eq_ignore_ascii_case("chat") || op.eq_ignore_ascii_case("tchat") {
        if args.argc() < 2 {
            return out;
        }
        let raw = args.args_from(1);
        let clean = strip_colors(raw.trim().trim_matches('"')).trim().to_owned();
        if !clean.is_empty() {
            out.push(BotTriggerEvent::HumanChatRequest {
                sender_slot: None,
                team: None,
                is_voice: false,
                text: clean,
                level_time_ms,
            });
        }
        return out;
    }

    if op.eq_ignore_ascii_case("vchat") || op.eq_ignore_ascii_case("vtchat") {
        // W:ET `G_VoiceTo`: `vtchat <voiceOnly> <senderSlot> <color> <macroId> [customText]`.
        if args.argc() >= 5 {
            let sender_slot = args.argv(2).trim().parse::<usize>().ok();
            let macro_id = strip_colors(args.argv(4).trim().trim_matches('"'))
                .trim()
                .to_owned();
            if !macro_id.is_empty() {
                out.push(BotTriggerEvent::HumanChatRequest {
                    sender_slot,
                    team: None,
                    is_voice: true,
                    text: macro_id,
                    level_time_ms,
                });
            }
        } else if args.argc() >= 2 {
            let text = strip_colors(args.args_from(1).trim().trim_matches('"'))
                .trim()
                .to_owned();
            if !text.is_empty() {
                out.push(BotTriggerEvent::HumanChatRequest {
                    sender_slot: None,
                    team: None,
                    is_voice: true,
                    text,
                    level_time_ms,
                });
            }
        }
        return out;
    }

    if op.eq_ignore_ascii_case("cs") && args.argc() >= 3 {
        if let Ok(index) = args.argv(1).trim().parse::<u16>() {
            let value = args.argv(2).to_owned();
            out.push(BotTriggerEvent::ConfigstringUpdated {
                index,
                value,
                level_time_ms,
            });
        }
        return out;
    }

    out
}

/// Classify a color-stripped W:ET map announcement string into a typed `OnTrigger` event.
#[must_use]
pub fn classify_announcement_trigger(
    clean_text: &str,
    level_time_ms: i32,
) -> Option<BotTriggerEvent> {
    let trimmed = clean_text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let team = infer_announcement_team(&lower);

    if lower.contains("planted") && !lower.contains("landmine") {
        return Some(BotTriggerEvent::DynamitePlanted {
            target_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("defused") || lower.contains("disarmed") {
        return Some(BotTriggerEvent::DynamiteDefused {
            target_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if is_mover_text(&lower) && (lower.contains("damaged") || lower.contains("immobilized")) {
        return Some(BotTriggerEvent::MoverDamaged {
            target_text: trimmed.to_owned(),
            level_time_ms,
        });
    }
    if is_mover_text(&lower) && lower.contains("repaired") {
        return Some(BotTriggerEvent::MoverRepaired {
            target_text: trimmed.to_owned(),
            level_time_ms,
        });
    }
    if lower.contains("have stolen") || lower.contains("has stolen") || lower.contains("stolen") {
        return Some(BotTriggerEvent::FlagStolen {
            item_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("dropped") && is_carryable_text(&lower) {
        return Some(BotTriggerEvent::FlagDropped {
            item_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("returned") && is_carryable_text(&lower) {
        return Some(BotTriggerEvent::FlagReturned {
            item_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("secured")
        || lower.contains("transmitted")
        || lower.contains("escaped with")
        || lower.contains("delivered")
        || (lower.contains("captured") && is_carryable_text(&lower))
    {
        return Some(BotTriggerEvent::FlagCaptured {
            item_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("captured") || lower.contains("reclaimed") {
        return Some(BotTriggerEvent::CheckpointCaptured {
            target_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("constructed") || lower.contains("built") || lower.contains("rebuilt") {
        return Some(BotTriggerEvent::ConstructibleBuilt {
            target_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    if lower.contains("destroyed") || lower.contains("blown") || lower.contains("breached") {
        if is_constructible_text(&lower) {
            return Some(BotTriggerEvent::ConstructibleDestroyed {
                target_text: trimmed.to_owned(),
                team,
                level_time_ms,
            });
        }
        return Some(BotTriggerEvent::ObjectiveDestroyed {
            target_text: trimmed.to_owned(),
            team,
            level_time_ms,
        });
    }
    None
}

fn infer_announcement_team(lower: &str) -> Option<BotTeam> {
    let axis_pos = lower.find("axis");
    let allies_pos = lower.find("allied").or_else(|| lower.find("allies"));
    match (axis_pos, allies_pos) {
        (Some(a), Some(b)) => Some(if a < b { BotTeam::Axis } else { BotTeam::Allies }),
        (Some(_), None) => Some(BotTeam::Axis),
        (None, Some(_)) => Some(BotTeam::Allies),
        (None, None) => None,
    }
}

fn is_mover_text(lower: &str) -> bool {
    lower.contains("tank")
        || lower.contains("truck")
        || lower.contains("tug")
        || lower.contains("train")
        || lower.contains("vehicle")
}

fn is_carryable_text(lower: &str) -> bool {
    lower.contains("gold")
        || lower.contains("document")
        || lower.contains("docs")
        || lower.contains("radar")
        || lower.contains("part")
        || lower.contains("objective")
        || lower.contains("keycard")
        || lower.contains("fuel")
        || lower.contains("flag")
        || lower.contains("crate")
}

fn is_constructible_text(lower: &str) -> bool {
    lower.contains("command post")
        || lower.contains("bridge")
        || lower.contains("barrier")
        || lower.contains("ramp")
        || lower.contains("mg42")
        || lower.contains("mg nest")
        || lower.contains("construct")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_et_server_commands_into_typed_trigger_events() {
        let planted = parse_server_command_to_triggers(
            "cpm \"^3Planted at the Old City Wall!\"",
            1_000,
        );
        assert_eq!(planted.len(), 2);
        assert!(matches!(
            &planted[0],
            BotTriggerEvent::ObjectiveAnnouncement {
                channel: ServerCommandChannel::Cpm,
                clean_text,
                ..
            } if clean_text == "Planted at the Old City Wall!"
        ));
        assert!(matches!(
            &planted[1],
            BotTriggerEvent::DynamitePlanted { target_text, .. }
                if target_text == "Planted at the Old City Wall!"
        ));

        let built = parse_server_command_to_triggers(
            "wm_announce \"Allied Command Post constructed. Charge speed increased!\"",
            2_000,
        );
        assert!(matches!(
            built.get(1),
            Some(BotTriggerEvent::ConstructibleBuilt {
                team: Some(BotTeam::Allies),
                ..
            })
        ));

        let blown = parse_server_command_to_triggers(
            "wm_announce \"Allies have breached the Old City wall!\"",
            3_000,
        );
        assert!(matches!(
            blown.get(1),
            Some(BotTriggerEvent::ObjectiveDestroyed {
                team: Some(BotTeam::Allies),
                ..
            })
        ));

        let stolen = parse_server_command_to_triggers(
            "cp \"Allies have stolen the Gold Bars!\"",
            4_000,
        );
        assert!(matches!(
            stolen.get(1),
            Some(BotTriggerEvent::FlagStolen {
                team: Some(BotTeam::Allies),
                ..
            })
        ));

        let tank_dmg = parse_server_command_to_triggers(
            "wm_announce \"The Tank has been damaged!\"",
            5_000,
        );
        assert!(matches!(
            tank_dmg.get(1),
            Some(BotTriggerEvent::MoverDamaged { .. })
        ));

        let voice = parse_server_command_to_triggers("vtchat 0 3 2 Medic", 6_000);
        assert_eq!(
            voice,
            vec![BotTriggerEvent::HumanChatRequest {
                sender_slot: Some(3),
                team: None,
                is_voice: true,
                text: "Medic".to_owned(),
                level_time_ms: 6_000,
            }]
        );
    }

    #[test]
    fn trigger_bus_deduplicates_same_tick_broadcasts_and_caps_capacity() {
        let mut bus = BotTriggerBus::new(4);
        bus.ingest_server_command("tchat \"Need a medic!\"", 500);
        bus.ingest_server_command("tchat \"Need a medic!\"", 500);
        assert_eq!(bus.events().len(), 1);

        for i in 0..10 {
            bus.ingest_server_command(&format!("chat \"msg {i}\""), 600 + i);
        }
        assert_eq!(bus.events().len(), 4);
    }
}
