//! Text and voice chat (ET:Legacy g_cmds.c `G_Say` / `G_SayTo` / `G_Voice` / `G_VoiceTo`).
//!
//! Native servers are parsed by cgame with the ET:Legacy profile, so every line uses the Legacy
//! wire formats:
//!
//! * `say` -> `chat "^7name^7: ^2msg" client`;
//! * `say_team` -> `tchat "^5msg" client x y z` (cgame adds `(name)` and the sender location);
//! * `say_buddy` -> `tchat "^3msg" client x y z` to the sender's fireteam;
//! * `say_teamnl` -> `chat "^7(name^7): ^5msg" client` to the team (no location);
//! * `vsay` / `vsay_team` / `vsay_buddy` (and the voice-only `vosay*`) ->
//!   `vchat voiceonly client id random vsayNum "custom"` and
//!   `vtchat` / `vbchat voiceonly client id x y z random vsayNum "custom"`.

use super::NativeVehicleGameHost;
use crate::game_abi::{GameEngineBridge, sanitized_player_name};
use crate::interest::EntityTeam;
use crate::vehicles::player::{DEFAULT_VOICE_CHATS_ALLOWED, NativePlayer, VOICE_CHAT_SQUELCH_MS};

/// `MAX_SAY_TEXT`.
const MAX_SAY_TEXT: usize = 150;
/// `G_Voice` reply once the squelch is full.
const VOICE_SPAM_MESSAGE: &str = "cp \"^1Spam Protection^7: VoiceChat ignored\"";
/// Voice id buffer (`bufferIndexCustom[32]`).
const MAX_VOICE_ID: usize = 31;
/// `CS_FIRETEAMS` (`893`), classic slots `0..12`.
const CS_FIRETEAMS: u16 = 893;
/// Classic `MAX_FIRETEAMS`.
const MAX_CLASSIC_FIRETEAMS: u16 = 12;
/// `CS_FIRETEAMS_EXT` (`923`), Native extended slots `12..32`.
const CS_FIRETEAMS_EXT: u16 = 923;
/// Extended Native fireteam slot count.
const MAX_FIRETEAMS_EXT: u16 = 20;

/// `SAY_ALL` / `SAY_TEAM` / `SAY_BUDDY` / `SAY_TEAMNL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum SayMode {
    All,
    Team,
    Buddy,
    TeamNoLocation,
}

/// `OnSameTeam`: spectators chat with spectators, players with their own team.
fn on_same_team(a: &NativePlayer, b: &NativePlayer) -> bool {
    a.spectator == b.spectator
        && (a.spectator || (a.team == b.team && a.team != EntityTeam::Neutral))
}

/// Chat text for the wire: control characters dropped and `"` (which would end the quoted
/// argument) turned into `'`, capped at `max` characters.
pub(in crate::vehicles) fn clean_chat_text(raw: &str, max: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '"' { '\'' } else { c })
        .take(max)
        .collect()
}

/// `ConcatArgs(start)`.
fn concat_args(engine: &dyn GameEngineBridge, start: usize) -> String {
    let mut out = String::new();
    for i in start..engine.argc() {
        if i > start {
            out.push(' ');
        }
        out.push_str(&engine.argv(i));
    }
    out
}

/// The `CS_FIRETEAMS` member mask (`\c\<hex>`) of the fireteam `client` belongs to, if any.
fn fireteam_mask(engine: &dyn GameEngineBridge, client: i32) -> Option<u128> {
    let bit = 1u128.checked_shl(u32::try_from(client).ok()?)?;
    let slots = (0..MAX_CLASSIC_FIRETEAMS)
        .map(|s| CS_FIRETEAMS + s)
        .chain((0..MAX_FIRETEAMS_EXT).map(|s| CS_FIRETEAMS_EXT + s));
    slots
        .filter_map(|idx| {
            let cs = engine.get_configstring(idx);
            let hex = etgold_cvar::info_value(&cs, "c")?.trim().to_owned();
            if hex.is_empty() || hex.len() > 32 {
                return None;
            }
            u128::from_str_radix(&hex, 16).ok()
        })
        .find(|mask| mask & bit != 0)
}

fn in_mask(mask: Option<u128>, client: i32) -> bool {
    let Some(mask) = mask else {
        return false;
    };
    u32::try_from(client)
        .ok()
        .and_then(|c| 1u128.checked_shl(c))
        .is_some_and(|bit| mask & bit != 0)
}

/// `(int)ent->s.pos.trBase` of the sender.
fn origin_ints(p: &NativePlayer) -> [i32; 3] {
    let o = p.pm_ps.origin;
    [o.x as i32, o.y as i32, o.z as i32]
}

impl NativeVehicleGameHost {
    /// Handle a chat or voice chat client command; returns `false` for anything else.
    pub(super) fn handle_chat_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let cmd = engine.argv(0).to_ascii_lowercase();
        let mode = match cmd.as_str() {
            "say" => SayMode::All,
            "say_team" => SayMode::Team,
            "say_buddy" => SayMode::Buddy,
            "say_teamnl" => SayMode::TeamNoLocation,
            "vsay" | "vosay" => {
                self.voice_command(client_num, SayMode::All, cmd == "vosay", engine);
                return true;
            }
            "vsay_team" | "vosay_team" => {
                self.voice_command(client_num, SayMode::Team, cmd == "vosay_team", engine);
                return true;
            }
            "vsay_buddy" | "vosay_buddy" => {
                self.voice_command(client_num, SayMode::Buddy, cmd == "vosay_buddy", engine);
                return true;
            }
            _ => return false,
        };
        // `G_Say_f`: nothing to say without an argument.
        if engine.argc() < 2 {
            return true;
        }
        let text = clean_chat_text(&concat_args(engine, 1), MAX_SAY_TEXT);
        self.say(client_num, mode, &text, engine);
        true
    }

    /// `G_Say` -> `G_SayTo` for every eligible recipient.
    pub(in crate::vehicles) fn say(
        &mut self,
        client_num: i32,
        mode: SayMode,
        text: &str,
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(sender) = self.players.get(&client_num) else {
            return;
        };
        let name = sanitized_player_name(engine, client_num);
        let [x, y, z] = origin_ints(sender);
        let line = match mode {
            SayMode::All => format!("chat \"^7{name}^7: ^2{text}\" {client_num}"),
            SayMode::TeamNoLocation => format!("chat \"^7({name}^7): ^5{text}\" {client_num}"),
            SayMode::Team => format!("tchat \"^5{text}\" {client_num} {x} {y} {z}"),
            SayMode::Buddy => format!("tchat \"^3{text}\" {client_num} {x} {y} {z}"),
        };
        if mode == SayMode::All {
            engine.send_server_command(-1, &line);
            return;
        }
        let fireteam = if mode == SayMode::Buddy {
            fireteam_mask(engine, client_num)
        } else {
            None
        };
        let recipients: Vec<i32> = self
            .players
            .iter()
            .filter(|&(&cid, p)| {
                if mode == SayMode::Buddy {
                    // Fireteam members only; a player outside a fireteam only sees their own.
                    cid == client_num || in_mask(fireteam, cid)
                } else {
                    on_same_team(sender, p)
                }
            })
            .map(|(&cid, _)| cid)
            .collect();
        for cid in recipients {
            engine.send_server_command(cid, &line);
        }
    }

    /// `G_Voice_f`: `vsay [vsayNum] <id> [custom text]`;
    /// `vsay_buddy <class|-1> <count> <clients...> [vsayNum] <id> [custom text]`.
    fn voice_command(
        &mut self,
        client_num: i32,
        mode: SayMode,
        voice_only: bool,
        engine: &mut dyn GameEngineBridge,
    ) {
        // Index of the first argument after the buddy target list.
        let base = if mode == SayMode::Buddy {
            let count = engine.argv(2).trim().parse::<usize>().unwrap_or(0).min(64);
            3 + count
        } else {
            1
        };
        if engine.argc() <= base {
            return;
        }
        let first = engine.argv(base);
        let (vsay_num, id_idx) = if first.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            (first.trim().parse::<i32>().unwrap_or(-1), base + 1)
        } else {
            (-1, base)
        };
        let id: String = engine
            .argv(id_idx)
            .chars()
            .filter(|c| !c.is_control() && !c.is_whitespace() && *c != '"')
            .take(MAX_VOICE_ID)
            .collect();
        if id.is_empty() {
            return;
        }
        let custom = clean_chat_text(&concat_args(engine, id_idx + 1), MAX_SAY_TEXT);
        let targets = if mode == SayMode::Buddy {
            let class: i32 = engine.argv(1).trim().parse().unwrap_or(-1);
            let count = engine.argv(2).trim().parse::<usize>().unwrap_or(0).min(64);
            let listed: Vec<i32> = (0..count)
                .filter_map(|i| engine.argv(3 + i).trim().parse::<i32>().ok())
                .collect();
            Some((class, listed))
        } else {
            None
        };
        self.voice(
            client_num,
            mode,
            &id,
            &custom,
            voice_only,
            vsay_num,
            targets,
            engine,
        );
    }

    /// `G_Voice` (spam squelch, then `G_VoiceTo` for every eligible human recipient).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn voice(
        &mut self,
        client_num: i32,
        mode: SayMode,
        id: &str,
        custom: &str,
        voice_only: bool,
        vsay_num: i32,
        buddy_targets: Option<(i32, Vec<i32>)>,
        engine: &mut dyn GameEngineBridge,
    ) {
        let allowed = engine
            .cvar_string("g_voiceChatsAllowed")
            .trim()
            .parse::<i32>()
            .unwrap_or(DEFAULT_VOICE_CHATS_ALLOWED);
        let now = self.last_frame_time;
        let Some(sender) = self.players.get_mut(&client_num) else {
            return;
        };
        sender.voice_squelch_ms = sender
            .voice_squelch_ms
            .saturating_sub(now.saturating_sub(sender.voice_prev_ms))
            .max(0);
        sender.voice_prev_ms = now;
        if sender.voice_squelch_ms >= VOICE_CHAT_SQUELCH_MS {
            engine.send_server_command(client_num, VOICE_SPAM_MESSAGE);
            return;
        }
        if allowed <= 0 {
            return;
        }
        sender.voice_squelch_ms = sender
            .voice_squelch_ms
            .saturating_add(VOICE_CHAT_SQUELCH_MS / allowed);

        // `random()`: `[0, 1]`, picks the voice variant on every client alike.
        let random = (self.crandom() + 1.0) * 0.5;
        let Some(sender) = self.players.get(&client_num) else {
            return;
        };
        let [x, y, z] = origin_ints(sender);
        let voice = u8::from(voice_only);
        let tail = format!("{random:.6} {vsay_num} \"{custom}\"");
        let line = match mode {
            SayMode::All => format!("vchat {voice} {client_num} {id} {tail}"),
            SayMode::Buddy => format!("vbchat {voice} {client_num} {id} {x} {y} {z} {tail}"),
            SayMode::Team | SayMode::TeamNoLocation => {
                format!("vtchat {voice} {client_num} {id} {x} {y} {z} {tail}")
            }
        };
        let fireteam = if mode == SayMode::Buddy {
            fireteam_mask(engine, client_num)
        } else {
            None
        };
        let recipients: Vec<i32> = self
            .players
            .iter()
            .filter(|&(&cid, p)| {
                // `G_VoiceTo`: bots get no voice chats.
                if self.votes.is_bot_client(cid) {
                    return false;
                }
                match mode {
                    SayMode::All => true,
                    SayMode::Team | SayMode::TeamNoLocation => on_same_team(sender, p),
                    SayMode::Buddy => {
                        let Some((class, listed)) = &buddy_targets else {
                            return false;
                        };
                        if cid != client_num && *class != -1 && *class != p.player_class {
                            return false;
                        }
                        if !listed.is_empty() && !listed.contains(&cid) {
                            return false;
                        }
                        cid == client_num || in_mask(fireteam, cid)
                    }
                }
            })
            .map(|(&cid, _)| cid)
            .collect();
        for cid in recipients {
            engine.send_server_command(cid, &line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::clean_chat_text;

    #[test]
    fn chat_text_cannot_break_out_of_the_quoted_argument() {
        assert_eq!(clean_chat_text("hi \"all\"\n\u{1b}x", 150), "hi 'all'x");
        assert_eq!(clean_chat_text(&"a".repeat(400), 150).len(), 150);
    }
}
