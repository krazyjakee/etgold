//! Bottom-middle chat / console notify rows and interactive `messagemode` typing.

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;

use crate::ui::state::{
    ChatChannel, ChatSubmitEvent, CvarStore, HudViewModel, Team, UiOverlays, UiScreen,
};
use crate::ui::virtual_screen::et_textscale_to_virtual_px;

use super::text::spawn_quake_text;
use super::{HudChatLogContainer, TS_CHAT};

/// Rebuilds the bottom-middle short-messaging / chat rows (`CG_DrawTeamInfo` + `Con_DrawNotify`):
/// recent console notify lines (respecting `con_notifytime` / `con_numNotifies`) together with the
/// newest `cg_teamChatHeight` chat lines, team and fireteam chat on a team-coloured background.
#[allow(clippy::too_many_arguments)]
pub fn update_hud_feeds_system(
    mut commands: Commands,
    screen: Option<Res<State<UiScreen>>>,
    time: Option<Res<Time>>,
    overlays: Option<Res<UiOverlays>>,
    console: Option<Res<crate::ui::console::ConsoleState>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    mut last: Local<Vec<(Option<ChatChannel>, String)>>,
    chat_log_root: Query<Entity, With<HudChatLogContainer>>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let draw_notify = cvars.0.get_bool("con_drawnotify").unwrap_or(false);
    let console_open = overlays.as_deref().is_some_and(|o| o.show_console)
        || console.as_deref().is_some_and(|c| c.open_fraction > 0.01);
    let has_notify_candidates =
        draw_notify && !console_open && console.as_deref().is_some_and(|c| !c.notify.is_empty());
    if hud.chat_log.is_empty() && !has_notify_candidates && last.is_empty() {
        return;
    }
    let console_changed = console.as_ref().is_some_and(|c| c.is_changed());
    let overlays_changed = overlays.as_ref().is_some_and(|o| o.is_changed());
    if !hud.is_changed()
        && !cvars.is_changed()
        && !console_changed
        && !overlays_changed
        && !has_notify_candidates
        && !last.is_empty()
    {
        return;
    }

    let now = time.as_deref().map_or_else(
        || console.as_deref().map_or(0.0, |c| c.now),
        Time::elapsed_secs_f64,
    );
    let notify_time = cvars
        .0
        .get_f32("con_notifytime")
        .unwrap_or(crate::ui::console::DEFAULT_NOTIFY_TIME);
    let max_notifies = cvars
        .0
        .get_i32("con_numNotifies")
        .map_or(crate::ui::console::DEFAULT_NUM_NOTIFIES, |n| {
            usize::try_from(n).unwrap_or(0)
        })
        .min(crate::ui::console::MAX_NOTIFY_LINES);
    let notify_lines: Vec<&str> = if has_notify_candidates {
        console
            .as_deref()
            .map(|c| c.notify_lines(now, notify_time, max_notifies))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let height = cvars
        .0
        .get_i32("cg_teamChatHeight")
        .unwrap_or(crate::ui::chat::DEFAULT_TEAM_CHAT_HEIGHT)
        .clamp(0, 32) as usize;
    let chat_start = hud.chat_log.len().saturating_sub(height);
    let visible_chat = &hud.chat_log[chat_start..];
    let total_limit = height.max(max_notifies);
    let notify_cap = total_limit.saturating_sub(visible_chat.len());
    let notify_start = notify_lines.len().saturating_sub(notify_cap);
    let visible_notify = &notify_lines[notify_start..];

    // Compare against the drawn rows before formatting / cloning anything.
    if last.len() == visible_notify.len() + visible_chat.len()
        && last[..visible_notify.len()]
            .iter()
            .zip(visible_notify)
            .all(|((ch, text), line)| ch.is_none() && text.as_str() == *line)
        && last[visible_notify.len()..]
            .iter()
            .zip(visible_chat)
            .all(|((ch, text), entry)| *ch == Some(entry.channel) && chat_row_is(text, entry))
    {
        return;
    }

    let mut rows: Vec<(Option<ChatChannel>, String)> =
        Vec::with_capacity(visible_notify.len() + visible_chat.len());
    for &line in visible_notify {
        rows.push((None, line.to_owned()));
    }
    for entry in visible_chat {
        // Server chat lines arrive pre-formatted (`name^7: text`) with no sender.
        let text = if entry.sender.is_empty() {
            entry.message.clone()
        } else {
            format!("{}^7: {}", entry.sender, entry.message)
        };
        rows.push((Some(entry.channel), text));
    }
    if *last == rows {
        return;
    }
    let team_bg = match hud.team {
        Team::Axis => Color::srgba(0.75, 0.0, 0.0, 0.2),
        Team::Allies => Color::srgba(0.0, 0.0, 0.75, 0.2),
        Team::Spectator => Color::srgba(0.5, 0.5, 0.5, 0.2),
    };
    let chat_px = et_textscale_to_virtual_px(TS_CHAT);
    if let Ok(chat_entity) = chat_log_root.single() {
        commands.entity(chat_entity).despawn_related::<Children>();
        commands.entity(chat_entity).with_children(|parent| {
            for (channel, text) in &rows {
                let bg = match channel {
                    None | Some(ChatChannel::Global) => Color::NONE,
                    Some(ChatChannel::Team | ChatChannel::Fireteam) => team_bg,
                };
                parent
                    .spawn((Node::default(), BackgroundColor(bg)))
                    .with_children(|row| spawn_quake_text(row, text, chat_px, 1.0));
            }
        });
    }
    *last = rows;
}

/// Whether `text` is the drawn row for `entry` (`message`, or `sender^7: message`).
pub(super) fn chat_row_is(text: &str, entry: &crate::ui::state::ChatEntry) -> bool {
    if entry.sender.is_empty() {
        text == entry.message
    } else {
        text.strip_prefix(entry.sender.as_str())
            .and_then(|rest| rest.strip_prefix("^7: "))
            .is_some_and(|message| message == entry.message)
    }
}
/// Handles interactive in-game chat typing (`messagemode` / `messagemode2` / `messagemode3`).
///
/// Quick-voice (`vsay`) menus are handled by [`crate::ui::quickmessage`]; vote keys flow
/// exclusively through the Quake keybind table (`bind F1 "vote yes"`, `bind F2 "vote no"`)
/// and authoritative server `CS_VOTE_*` configstrings.
#[allow(clippy::too_many_arguments)]
pub fn handle_hud_interactive_input_system(
    screen: Res<State<UiScreen>>,
    mut key_messages: MessageReader<KeyboardInput>,
    menu_pad: Option<Res<crate::ui::controller_nav::MenuPad>>,
    mut overlays: ResMut<UiOverlays>,
    mut hud: ResMut<HudViewModel>,
    mut chat_writer: MessageWriter<ChatSubmitEvent>,
    mut was_typing: Local<bool>,
    mut editor: Local<crate::ui::chat::ChatLineEditor>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    mut clipboard: Option<ResMut<bevy_egui::EguiClipboard>>,
) {
    use crate::ui::chat::ChatLineEditor;
    let typing = *screen.get() == UiScreen::InGame
        && !overlays.show_console
        && !overlays.show_settings
        && overlays.show_chat_input;
    let just_opened = typing && !*was_typing;
    *was_typing = typing;
    // `KeyboardInput` is double-buffered and a reader only advances when drained, so always
    // consume it while the prompt is not taking text, and drop the frame it opens on: that
    // frame holds the `T` / `Y` / `U` trigger and any gameplay keys pressed alongside it.
    if !typing || just_opened {
        if just_opened {
            hud.chat_cursor = hud.chat_draft.chars().count();
            editor.reset_browse();
        }
        key_messages.clear();
        return;
    }

    let pad_key = menu_pad.as_deref().and_then(|m| m.chat_key.as_ref());
    if key_messages.is_empty() && pad_key.is_none() {
        return;
    }
    let held = |codes: [KeyCode; 2]| keys.as_deref().is_some_and(|k| k.any_pressed(codes));
    let ctrl = held([KeyCode::ControlLeft, KeyCode::ControlRight]);
    let shift = held([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    // Active chat input typing capture (`Field_KeyDownEvent` / `Field_CharEvent`).
    let hud = &mut *hud;
    let (draft, cursor) = (&mut hud.chat_draft, &mut hud.chat_cursor);
    ChatLineEditor::clamp(draft, cursor);
    for key in key_messages
        .read()
        .filter(|ev| ev.state == ButtonState::Pressed)
        .map(|ev| &ev.logical_key)
        .chain(pad_key)
    {
        let paste = (ctrl && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("v")))
            || (shift && *key == Key::Insert);
        if paste {
            if let Some(text) = clipboard.as_deref_mut().and_then(|c| c.get_text()) {
                ChatLineEditor::insert(draft, cursor, text.lines().next().unwrap_or(""));
            }
            continue;
        }
        match key {
            Key::Escape => {
                overlays.show_chat_input = false;
                draft.clear();
                *cursor = 0;
            }
            Key::Enter => {
                let text = std::mem::take(draft);
                *cursor = 0;
                let trimmed = text.trim();
                editor.push_history(trimmed);
                if !trimmed.is_empty() {
                    let channel = overlays.chat_channel;
                    // The server echoes the line back as `chat` / `tchat`.
                    chat_writer.write(ChatSubmitEvent {
                        channel,
                        text: trimmed.to_owned(),
                    });
                }
                overlays.show_chat_input = false;
            }
            Key::Backspace => ChatLineEditor::backspace(draft, cursor),
            Key::Delete => ChatLineEditor::delete(draft, *cursor),
            Key::ArrowLeft => *cursor = cursor.saturating_sub(1),
            Key::ArrowRight => {
                *cursor += 1;
                ChatLineEditor::clamp(draft, cursor);
            }
            Key::Home => *cursor = 0,
            Key::End => *cursor = draft.chars().count(),
            Key::ArrowUp => editor.recall(true, draft, cursor),
            Key::ArrowDown => editor.recall(false, draft, cursor),
            Key::Space => ChatLineEditor::insert(draft, cursor, " "),
            Key::Character(s) if !ctrl => ChatLineEditor::insert(draft, cursor, s),
            _ => {}
        }
    }
}
