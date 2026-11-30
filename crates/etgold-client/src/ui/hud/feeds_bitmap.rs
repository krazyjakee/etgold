//! HUD chat feed, bitmap font glyph rendering, and interactive chat/vote keyboard input.

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;
use etgold_cvar::{EtColor, parse_color_spans};

use crate::ui::fonts::{CustomFonts, EtVfsFonts, layout_et_text};
use crate::ui::state::{
    ChatChannel, ChatSubmitEvent, CvarStore, HudViewModel, Team, UiOverlays, UiScreen,
};
use crate::ui::theme;
use crate::ui::virtual_screen::et_textscale_to_virtual_px;

use super::{HudBitmapLabel, HudBitmapTwin, HudChatLogContainer, HudFontPx, HudViewport, TS_CHAT};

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

/// Spawns one shadowed Quake-coloured text line sized in virtual units, with `alpha` applied to
/// every span (popup fades).
pub fn spawn_quake_text(
    parent: &mut ChildSpawnerCommands<'_>,
    quake_text: &str,
    font_px: f32,
    alpha: f32,
) {
    let spans = parse_color_spans(quake_text);
    let a = alpha.clamp(0.0, 1.0);
    parent
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(font_px)),
            HudFontPx(font_px),
            TextColor(theme::TEXT_PARCHMENT.with_alpha(a)),
            TextShadow {
                offset: Vec2::splat(1.0),
                color: Color::srgba(0.0, 0.0, 0.0, 0.8 * a),
            },
        ))
        .with_children(|text_root| {
            for span in spans {
                let color = if span.color == EtColor::WHITE {
                    theme::TEXT_PARCHMENT
                } else {
                    theme::et_color_to_bevy(span.color)
                };
                text_root.spawn((
                    TextSpan::new(span.text),
                    TextFont::from_font_size(FontSize::Px(font_px)),
                    HudFontPx(font_px),
                    TextColor(color.with_alpha(color.alpha() * a)),
                ));
            }
        });
}

/// Pooled glyph quad child of a [`HudBitmapLabel`]: the shadow pass slots followed by the
/// character slots, repositioned in place when the label text changes (no despawn / respawn
/// churn per shot). Slots beyond the current text are hidden and kept for reuse.
#[derive(Component, Debug)]
pub struct HudBitmapGlyph;

/// Rebuilds [`HudBitmapLabel`] glyph quads from the VFS `ariblk_27` atlas and toggles the TTF
/// twins (bundled font) when the glyph font is unavailable. Glyph children are pooled
/// ([`HudBitmapGlyph`]) and updated in place.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_hud_bitmap_text_system(
    mut commands: Commands,
    fonts: Res<EtVfsFonts>,
    custom: Option<Res<CustomFonts>>,
    viewport: Res<HudViewport>,
    ui_scale: Res<UiScale>,
    mut labels: Query<
        (
            Entity,
            Ref<HudBitmapLabel>,
            &mut Visibility,
            Option<&Children>,
        ),
        (Without<HudBitmapTwin>, Without<HudBitmapGlyph>),
    >,
    mut twins: Query<
        &mut Visibility,
        (
            With<HudBitmapTwin>,
            Without<HudBitmapLabel>,
            Without<HudBitmapGlyph>,
        ),
    >,
    mut glyphs: Query<
        (&mut Node, &mut ImageNode, &mut Visibility),
        (
            With<HudBitmapGlyph>,
            Without<HudBitmapLabel>,
            Without<HudBitmapTwin>,
        ),
    >,
) {
    // A `cg_customFont1` TrueType face replaces the stock glyph font (TTF twins shown).
    let custom_hud = custom.as_ref().is_some_and(|c| c.hud.is_some());
    let has_vfs_hud = !custom_hud && (fonts.hud.is_some() || fonts.hud_small.is_some());
    let (label_vis, twin_vis) = if has_vfs_hud {
        (Visibility::Inherited, Visibility::Hidden)
    } else {
        (Visibility::Hidden, Visibility::Inherited)
    };
    for mut vis in &mut twins {
        vis.set_if_neq(twin_vis);
    }

    let relayout_all = fonts.is_changed()
        || viewport.is_changed()
        || ui_scale.is_changed()
        || custom.as_ref().is_some_and(|c| c.is_changed());
    let k = viewport.0.scale / ui_scale.0.max(0.01);
    for (entity, label, mut vis, children) in &mut labels {
        vis.set_if_neq(label_vis);
        if !relayout_all && !label.is_changed() {
            continue;
        }
        // Every child of a label is a pooled glyph slot, in draw order.
        let pool: &[Entity] = children.map_or(&[][..], |c| &c[..]);
        let mut used = 0_usize;
        let font = (!custom_hud)
            .then(|| fonts.best_hud_for_px(et_textscale_to_virtual_px(label.textscale)))
            .flatten();
        if let Some(font) = font {
            let layout = layout_et_text(&font.info, &label.text, label.textscale);
            let off_x = match label.align {
                Justify::Center => (label.box_size.x - layout.width) * 0.5,
                Justify::Right | Justify::End => label.box_size.x - layout.width,
                _ => 0.0,
            };
            let off_y = (label.box_size.y - layout.height) * 0.5;
            // Shadow pass (ITEM_TEXTSTYLE_SHADOWED, 1 unit offset) then the glyphs.
            for (shadow_pass, offset) in [(true, 1.0_f32), (false, 0.0)] {
                for quad in &layout.quads {
                    let Some((handle, size)) = font.pages.get(quad.page) else {
                        continue;
                    };
                    let size = size.as_vec2();
                    let color = if shadow_pass {
                        Color::srgba(0.0, 0.0, 0.0, 0.8)
                    } else if quad.color == EtColor::WHITE {
                        label.color
                    } else {
                        theme::et_color_to_bevy(quad.color)
                    };
                    let (left, top, width, height) = (
                        Val::Px((off_x + quad.x + offset) * k),
                        Val::Px((off_y + quad.y + offset) * k),
                        Val::Px(quad.w * k),
                        Val::Px(quad.h * k),
                    );
                    let rect = Some(Rect::new(
                        quad.uv[0] * size.x,
                        quad.uv[1] * size.y,
                        quad.uv[2] * size.x,
                        quad.uv[3] * size.y,
                    ));
                    if let Some(&slot) = pool.get(used)
                        && let Ok((mut node, mut image, mut slot_vis)) = glyphs.get_mut(slot)
                    {
                        if node.left != left
                            || node.top != top
                            || node.width != width
                            || node.height != height
                        {
                            node.left = left;
                            node.top = top;
                            node.width = width;
                            node.height = height;
                        }
                        if image.image != *handle || image.rect != rect || image.color != color {
                            image.image = handle.clone();
                            image.rect = rect;
                            image.color = color;
                        }
                        slot_vis.set_if_neq(Visibility::Inherited);
                    } else {
                        let child = commands
                            .spawn((
                                HudBitmapGlyph,
                                Node {
                                    position_type: PositionType::Absolute,
                                    left,
                                    top,
                                    width,
                                    height,
                                    ..default()
                                },
                                ImageNode {
                                    image: handle.clone(),
                                    rect,
                                    color,
                                    image_mode: NodeImageMode::Stretch,
                                    ..default()
                                },
                            ))
                            .id();
                        commands.entity(entity).add_child(child);
                    }
                    used += 1;
                }
            }
        }
        // Park the unused tail of the pool.
        for &slot in pool.iter().skip(used) {
            if let Ok((_, _, mut slot_vis)) = glyphs.get_mut(slot) {
                slot_vis.set_if_neq(Visibility::Hidden);
            }
        }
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

    if key_messages.is_empty() {
        return;
    }
    let held = |codes: [KeyCode; 2]| keys.as_deref().is_some_and(|k| k.any_pressed(codes));
    let ctrl = held([KeyCode::ControlLeft, KeyCode::ControlRight]);
    let shift = held([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    // Active chat input typing capture (`Field_KeyDownEvent` / `Field_CharEvent`).
    let hud = &mut *hud;
    let (draft, cursor) = (&mut hud.chat_draft, &mut hud.chat_cursor);
    ChatLineEditor::clamp(draft, cursor);
    for ev in key_messages.read() {
        if ev.state != ButtonState::Pressed {
            continue;
        }
        let paste = (ctrl
            && matches!(&ev.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v")))
            || (shift && ev.logical_key == Key::Insert);
        if paste {
            if let Some(text) = clipboard.as_deref_mut().and_then(|c| c.get_text()) {
                ChatLineEditor::insert(draft, cursor, text.lines().next().unwrap_or(""));
            }
            continue;
        }
        match &ev.logical_key {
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
