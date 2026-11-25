//! In-game chat channels, location tags, `cg_teamChatsOnly` and name-mention highlighting
//! (Issue #91; ET:Legacy `cg_servercmds.c` `chat` / `tchat`, `CG_AddChatMention`,
//! `CG_BuildLocationString`, `BG_GetLocationString`).
//!
//! The bridge formats incoming `chat` / `tchat` lines with [`format_chat_line`]; the HUD draws
//! the last `cg_teamChatHeight` lines for `cg_teamChatTime` ms with a team-coloured background
//! for team / fireteam chat.

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, strip_colors};

use crate::ui::state::{ChatChannel, CvarStore};

/// `cg_teamChatTime` default (ms).
pub const DEFAULT_TEAM_CHAT_TIME_MS: i32 = 8000;
/// `cg_teamChatHeight` default (`TEAMCHAT_HEIGHT`).
pub const DEFAULT_TEAM_CHAT_HEIGHT: i32 = 8;
/// Prefix `CG_AddChatMention` puts in front of a line mentioning the local player.
pub const MENTION_PREFIX: &str = "^3> ^7";
/// Sound played for a mention (`cg_teamChatMention`).
pub const MENTION_SOUND: &str = "sound/misc/talk.wav";

/// Registers the chat cvars (ET:Legacy names and defaults).
pub struct ChatPlugin;

impl Plugin for ChatPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_chat_cvars(&mut cvars);
        }
    }
}

/// `cg_teamChatTime`, `cg_teamChatHeight`, `cg_teamChatsOnly`, `cg_teamChatMention`.
pub fn register_chat_cvars(cvars: &mut CvarStore) {
    let reg = &mut cvars.0;
    let _ = reg.register_i32(
        "cg_teamChatTime",
        DEFAULT_TEAM_CHAT_TIME_MS,
        CvarFlags::ARCHIVE,
    );
    let _ = reg.register_i32(
        "cg_teamChatHeight",
        DEFAULT_TEAM_CHAT_HEIGHT,
        CvarFlags::ARCHIVE,
    );
    let _ = reg.register_i32("cg_teamChatsOnly", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_teamChatMention", 1, CvarFlags::ARCHIVE);
}

/// One received chat line (`chat` / `tchat`) with the context needed to format it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingChat<'a> {
    /// `Cmd_Argv(1)`.
    pub text: &'a str,
    /// Sending client (`None` = console).
    pub client_num: Option<i32>,
    /// `tchat` (team or fireteam).
    pub team_only: bool,
    /// Sender name (team chat carries only the message on ET:Legacy servers).
    pub sender_name: &'a str,
    /// Sender location (`BG_GetLocationString`), if known.
    pub location: Option<&'a str>,
}

/// Formatted chat line for the HUD and console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedChat {
    /// Channel (colour + background).
    pub channel: ChatChannel,
    /// Display text (Quake colour codes).
    pub text: String,
    /// The line mentions the local player (`^3> ` prefix added).
    pub mentioned: bool,
}

/// Formats a `chat` / `tchat` line like ET:Legacy:
///
/// * `chat` arrives as `name^7: ^2message` and is shown verbatim (global, green);
/// * ET:Legacy `tchat` arrives as `^5message` (team, cyan) / `^3message` (fireteam, yellow),
///   optionally `^5[nol]message`, and is shown as `(name^7)^3(location^3)^5: ^5message`;
/// * vanilla `tchat` lines already contain `(name^7): ` and are shown verbatim.
///
/// With `mention` enabled, a line from another client containing `@part` (3+ characters of the
/// local name, `CG_AddChatMention`) or the full local name is prefixed with [`MENTION_PREFIX`].
#[must_use]
pub fn format_chat_line(
    chat: &IncomingChat<'_>,
    local_client: i32,
    local_name: &str,
    mention: bool,
) -> FormattedChat {
    let mut channel = if chat.team_only {
        ChatChannel::Team
    } else {
        ChatChannel::Global
    };
    let mut text = chat.text.to_owned();
    if chat.team_only {
        let bytes = chat.text.as_bytes();
        if bytes.len() >= 2 && bytes[0] == b'^' {
            let color = char::from(bytes[1]);
            if color == '3' {
                channel = ChatChannel::Fireteam;
            }
            let body = &chat.text[2..];
            if !body.starts_with('(') {
                text = match body.strip_prefix("[nol]") {
                    Some(rest) => format!("({}^7)^{color}: {rest}", chat.sender_name),
                    None => match chat.location {
                        Some(loc) => {
                            format!("({}^7)^3({loc}^3)^{color}: {}", chat.sender_name, chat.text)
                        }
                        None => format!("({}^7)^{color}: {}", chat.sender_name, chat.text),
                    },
                };
            }
        }
    }

    let from_other = chat.client_num != Some(local_client);
    let mentioned = mention && from_other && mentions(&text, chat.sender_name, local_name);
    if mentioned {
        text = format!("{MENTION_PREFIX}{text}");
    }
    FormattedChat {
        channel,
        text,
        mentioned,
    }
}

/// `CG_AddChatMention`: `@word` (3+ chars, preceded by a space) found in the local name, or the
/// whole local name (3+ chars) in the message body. Case-insensitive, colour codes ignored.
#[must_use]
pub fn mentions(line: &str, sender_name: &str, local_name: &str) -> bool {
    let own = strip_colors(local_name).to_ascii_lowercase();
    if own.len() < 3 {
        return false;
    }
    let clean = strip_colors(line).to_ascii_lowercase();
    // Skip the sender name so a player whose name contains ours does not trigger.
    let sender = strip_colors(sender_name).to_ascii_lowercase();
    let body = clean
        .find(&sender)
        .filter(|_| !sender.is_empty())
        .map_or(clean.as_str(), |i| &clean[i + sender.len()..]);
    if let Some(at) = body.find('@')
        && (at == 0 || body.as_bytes()[at - 1] == b' ')
    {
        let word: &str = body[at + 1..].split(' ').next().unwrap_or("");
        if word.len() >= 3 && own.contains(word) {
            return true;
        }
    }
    body.contains(&own)
}

/// `cg_teamChatsOnly`: hides global chat in game (not for spectators); the console still prints it.
#[must_use]
pub const fn hidden_by_team_chats_only(
    channel: ChatChannel,
    team_chats_only: bool,
    spectator: bool,
) -> bool {
    team_chats_only && !spectator && matches!(channel, ChatChannel::Global)
}

/// Command-map grid of a map (`BG_InitLocations`): `world_mins` is the top-left corner
/// (`mapcoordsmins`, larger `y`), `world_maxs` the bottom-right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocationGrid {
    start: [f32; 2],
    step: [f32; 2],
}

impl LocationGrid {
    /// `BG_InitLocations(world_mins, world_maxs)`.
    #[must_use]
    pub fn new(world_mins: [f32; 2], world_maxs: [f32; 2]) -> Self {
        let span = [world_maxs[0] - world_mins[0], world_mins[1] - world_maxs[1]];
        let step = span.map(|s| {
            let mut step = 1200.0_f32;
            while s / step < 7.0 && step > 50.0 {
                step -= 50.0;
            }
            step
        });
        let frac = |i: usize| {
            let cells = span[i] / step[i];
            (cells - cells.trunc()) * step[i]
        };
        Self {
            start: [world_mins[0] + 0.5 * frac(0), world_mins[1] - 0.5 * frac(1)],
            step,
        }
    }

    /// Grid from a BSP world bounding box (`(min x, min y)` .. `(max x, max y)`).
    #[must_use]
    pub fn from_bounds(mins: [f32; 2], maxs: [f32; 2]) -> Self {
        Self::new([mins[0], maxs[1]], [maxs[0], mins[1]])
    }

    /// `BG_GetLocationString`: `"<column letter>,<row>"`.
    #[must_use]
    pub fn location(&self, x: f32, y: f32) -> String {
        let col = (((x - self.start[0]) / self.step[0]) as i32).clamp(0, 25);
        let row = (((self.start[1] - y) / self.step[1]) as i32).max(0);
        format!("{},{row}", char::from(b'A' + col as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat<'a>(text: &'a str, team_only: bool, loc: Option<&'a str>) -> IncomingChat<'a> {
        IncomingChat {
            text,
            client_num: Some(3),
            team_only,
            sender_name: "^1Bob",
            location: loc,
        }
    }

    #[test]
    fn channels_follow_command_and_color() {
        let global = format_chat_line(&chat("^1Bob^7: ^2hi", false, None), 1, "Me", true);
        assert_eq!(global.channel, ChatChannel::Global);
        assert_eq!(global.text, "^1Bob^7: ^2hi");

        let team = format_chat_line(&chat("^5push", true, Some("B,3")), 1, "Me", true);
        assert_eq!(team.channel, ChatChannel::Team);
        assert_eq!(team.text, "(^1Bob^7)^3(B,3^3)^5: ^5push");

        let ft = format_chat_line(&chat("^3[nol]go", true, Some("B,3")), 1, "Me", true);
        assert_eq!(ft.channel, ChatChannel::Fireteam);
        assert_eq!(ft.text, "(^1Bob^7)^3: go");

        // Vanilla `tchat` already carries the sender.
        let vanilla = format_chat_line(&chat("^5(^1Bob^7): ^5hi", true, None), 1, "Me", true);
        assert_eq!(vanilla.text, "^5(^1Bob^7): ^5hi");
    }

    #[test]
    fn mention_highlights_lines_naming_the_local_player() {
        let at = format_chat_line(
            &chat("^1Bob^7: ^2hey @play", false, None),
            1,
            "^4Player",
            true,
        );
        assert!(at.mentioned);
        assert!(at.text.starts_with(MENTION_PREFIX));
        let plain = format_chat_line(
            &chat("^1Bob^7: ^2nice shot player", false, None),
            1,
            "Player",
            true,
        );
        assert!(plain.mentioned);
        let none = format_chat_line(&chat("^1Bob^7: ^2hello", false, None), 1, "Player", true);
        assert!(!none.mentioned);
        // Too short, disabled, or our own line.
        assert!(!format_chat_line(&chat("^1Bob^7: @pl", false, None), 1, "Player", true).mentioned);
        assert!(
            !format_chat_line(&chat("^1Bob^7: player", false, None), 1, "Player", false).mentioned
        );
        assert!(
            !format_chat_line(&chat("^1Bob^7: player", false, None), 3, "Player", true).mentioned
        );
    }

    #[test]
    fn team_chats_only_hides_global_chat_for_players() {
        assert!(hidden_by_team_chats_only(ChatChannel::Global, true, false));
        assert!(!hidden_by_team_chats_only(ChatChannel::Global, true, true));
        assert!(!hidden_by_team_chats_only(ChatChannel::Team, true, false));
        assert!(!hidden_by_team_chats_only(
            ChatChannel::Global,
            false,
            false
        ));
    }

    #[test]
    fn location_grid_matches_bg_get_location_string() {
        // 8400 x 8400 map: 7 cells of 1200 units, no remainder.
        let grid = LocationGrid::new([-4200.0, 4200.0], [4200.0, -4200.0]);
        assert_eq!(grid.location(-4100.0, 4100.0), "A,0");
        assert_eq!(
            grid.location(-4200.0 + 1200.0 * 2.5, 4200.0 - 1200.0 * 3.5),
            "C,3"
        );
        assert_eq!(grid.location(-9999.0, 9999.0), "A,0");
        let same = LocationGrid::from_bounds([-4200.0, -4200.0], [4200.0, 4200.0]);
        assert_eq!(same, grid);
    }
}
