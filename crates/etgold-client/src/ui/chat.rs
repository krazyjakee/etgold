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

/// Longest chat line the prompt accepts (characters).
pub const MAX_CHAT_INPUT_CHARS: usize = 160;
/// Sent lines kept for `Up` / `Down` recall.
const MAX_CHAT_HISTORY: usize = 32;

/// Byte offset of character `index` in `text` (clamped to the end).
fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(i, _)| i)
}

/// The chat prompt's editable line (`Field_KeyDownEvent` / `Field_CharEvent`): a cursor
/// (character index) with `Left` / `Right` / `Home` / `End`, `Backspace` / `Delete` at the
/// cursor, pasted text and recall of sent lines.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatLineEditor {
    /// Sent lines, oldest first.
    history: Vec<String>,
    /// Position while browsing [`Self::history`] (`None` = editing a new line).
    browse: Option<usize>,
}

impl ChatLineEditor {
    /// Inserts `text` (control characters dropped) at `cursor`, up to
    /// [`MAX_CHAT_INPUT_CHARS`].
    pub fn insert(draft: &mut String, cursor: &mut usize, text: &str) {
        for ch in text.chars().filter(|c| !c.is_control()) {
            if draft.chars().count() >= MAX_CHAT_INPUT_CHARS {
                break;
            }
            let at = byte_at(draft, *cursor);
            draft.insert(at, ch);
            *cursor += 1;
        }
    }

    /// `Backspace`: deletes the character before the cursor.
    pub fn backspace(draft: &mut String, cursor: &mut usize) {
        if *cursor == 0 {
            return;
        }
        *cursor -= 1;
        let at = byte_at(draft, *cursor);
        if at < draft.len() {
            draft.remove(at);
        }
    }

    /// `Delete`: deletes the character under the cursor.
    pub fn delete(draft: &mut String, cursor: usize) {
        let at = byte_at(draft, cursor);
        if at < draft.len() {
            draft.remove(at);
        }
    }

    /// Clamps `cursor` to `draft`.
    pub fn clamp(draft: &str, cursor: &mut usize) {
        *cursor = (*cursor).min(draft.chars().count());
    }

    /// Records a sent line for recall (skipping repeats of the last one).
    pub fn push_history(&mut self, line: &str) {
        self.browse = None;
        if line.is_empty() || self.history.last().is_some_and(|l| l == line) {
            return;
        }
        if self.history.len() >= MAX_CHAT_HISTORY {
            self.history.remove(0);
        }
        self.history.push(line.to_owned());
    }

    /// Starts a new line (prompt opened).
    pub fn reset_browse(&mut self) {
        self.browse = None;
    }

    /// `Up` (`older = true`) / `Down`: replaces the draft with a sent line; `Down` past the
    /// newest one clears it.
    pub fn recall(&mut self, older: bool, draft: &mut String, cursor: &mut usize) {
        if self.history.is_empty() {
            return;
        }
        let last = self.history.len() - 1;
        self.browse = match (self.browse, older) {
            (None, true) => Some(last),
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) if i < last => Some(i + 1),
            (_, false) => None,
        };
        draft.clear();
        if let Some(i) = self.browse {
            draft.push_str(&self.history[i]);
        }
        *cursor = draft.chars().count();
    }
}

/// The prompt text with the cursor (`_`) drawn at `cursor`.
#[must_use]
pub fn draft_with_cursor(draft: &str, cursor: usize) -> String {
    let at = byte_at(draft, cursor);
    format!("{}_{}", &draft[..at], &draft[at..])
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

    #[test]
    fn chat_line_editor_moves_the_cursor_and_edits_in_place() {
        let (mut draft, mut cursor) = (String::new(), 0);
        ChatLineEditor::insert(&mut draft, &mut cursor, "helo");
        cursor -= 1; // Left
        ChatLineEditor::insert(&mut draft, &mut cursor, "l");
        assert_eq!((draft.as_str(), cursor), ("hello", 4));
        assert_eq!(draft_with_cursor(&draft, cursor), "hell_o");
        ChatLineEditor::delete(&mut draft, cursor); // Delete
        assert_eq!(draft, "hell");
        cursor = 0; // Home
        ChatLineEditor::backspace(&mut draft, &mut cursor);
        assert_eq!((draft.as_str(), cursor), ("hell", 0), "nothing before Home");
        ChatLineEditor::insert(&mut draft, &mut cursor, "ä\n");
        assert_eq!(
            (draft.as_str(), cursor),
            ("ähell", 1),
            "multibyte, controls dropped"
        );
        ChatLineEditor::backspace(&mut draft, &mut cursor);
        assert_eq!(draft, "hell");
        let long = "x".repeat(400);
        ChatLineEditor::insert(&mut draft, &mut cursor, &long);
        assert_eq!(draft.chars().count(), MAX_CHAT_INPUT_CHARS);
    }

    #[test]
    fn chat_history_recalls_sent_lines() {
        let mut ed = ChatLineEditor::default();
        ed.push_history("first");
        ed.push_history("second");
        ed.push_history("second");
        let (mut draft, mut cursor) = (String::from("typing"), 2);
        ed.recall(true, &mut draft, &mut cursor);
        assert_eq!((draft.as_str(), cursor), ("second", 6));
        ed.recall(true, &mut draft, &mut cursor);
        ed.recall(true, &mut draft, &mut cursor);
        assert_eq!(draft, "first", "stops at the oldest");
        ed.recall(false, &mut draft, &mut cursor);
        assert_eq!(draft, "second");
        ed.recall(false, &mut draft, &mut cursor);
        assert_eq!((draft.as_str(), cursor), ("", 0));
    }
}
