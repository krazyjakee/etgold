//! Translate menu commands into the primary egui pass, never into global gameplay keys.
//! Directional focus covers standard widgets. A separate pointer handles maps, dragging,
//! custom painted controls and scroll areas without warping the operating system cursor.

use bevy::input::keyboard::Key as ChatKey;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContext, EguiContexts, EguiInput, PrimaryEguiContext, egui};
use egui::{Color32, Event, Key, Modifiers, Pos2};

use super::{SettingsDraft, UiOverlays};
use crate::input::{
    ConsoleCommandEvent, ControllerGlyphStyle, GamepadTelemetry, InputSettings, InputState,
    PadKey as Pad, PadKeyInput,
};

/// A single source of active glyphs for gameplay prompts, including manually selected styles.
#[derive(bevy::ecs::system::SystemParam)]
pub struct PadHints<'w> {
    pad: Option<Res<'w, GamepadTelemetry>>,
    settings: Option<Res<'w, InputSettings>>,
}

impl PadHints<'_> {
    pub(super) fn style(&self) -> Option<ControllerGlyphStyle> {
        let pad = self.pad.as_deref().filter(|p| p.last_input_was_gamepad)?;
        let pref = self.settings.as_ref().map_or(0, |s| s.joy.glyph_style);
        Some(pad.effective_glyph_style(ControllerGlyphStyle::from_cvar(pref)))
    }
}

#[derive(Resource, Default)]
pub struct MenuPad {
    active: bool,
    pointer: Option<Pos2>,
    dragging: bool,
    repeat: Option<(Pad, f64)>,
    keyboard: bool,
    text_target: Option<egui::Id>,
    shifted: bool,
    cell: usize,
    style: ControllerGlyphStyle,
    pub(crate) chat_key: Option<ChatKey>,
}

impl MenuPad {
    pub(crate) fn active(&self) -> bool {
        self.active
    }

    fn direction(&mut self, keys: &ButtonInput<Pad>, now: f64) -> Option<Pad> {
        let directions = [Pad::DpadUp, Pad::DpadDown, Pad::DpadLeft, Pad::DpadRight];
        let held = directions
            .iter()
            .copied()
            .find(|&k| keys.just_pressed(k))
            .or_else(|| directions.into_iter().find(|&k| keys.pressed(k)));
        let Some(dir) = held else {
            self.repeat = None;
            return None;
        };
        if let Some((prev, deadline)) = self.repeat
            && dir == prev
            && !keys.just_pressed(dir)
        {
            if now < deadline {
                return None;
            }
            self.repeat = Some((dir, now + 0.095));
        } else {
            self.repeat = Some((dir, now + 0.36));
        }
        Some(dir)
    }
}

fn tap(events: &mut Vec<Event>, key: Key, shift: bool) {
    for pressed in [true, false] {
        events.push(Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers {
                shift,
                ..Default::default()
            },
        });
    }
}

fn click(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn stick(values: [f32; 2]) -> egui::Vec2 {
    let v = egui::vec2(values[0], values[1]);
    let length = v.length();
    if length.is_finite() && length > 0.10 {
        v / length * ((length.min(1.0) - 0.10) / 0.90).powf(1.5)
    } else {
        egui::Vec2::ZERO
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn feed_menu(
    mut contexts: Query<(&mut EguiContext, &mut EguiInput), With<PrimaryEguiContext>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    time: Res<Time<Real>>,
    input: Res<InputState>,
    settings: Res<InputSettings>,
    pad: Res<GamepadTelemetry>,
    mut buttons: ResMut<PadKeyInput>,
    overlays: Res<UiOverlays>,
    draft: Option<Res<SettingsDraft>>,
    mut menu: ResMut<MenuPad>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    if !menu.active
        && menu.chat_key.is_none()
        && (input.capture_gameplay_input || !pad.last_input_was_gamepad)
    {
        return;
    }
    menu.chat_key = None;
    let Ok((mut context, mut raw)) = contexts.single_mut() else {
        *menu = MenuPad::default();
        return;
    };
    let ctx = context.get_mut();
    let enabled = !input.capture_gameplay_input
        && pad.last_input_was_gamepad
        && pad.active_entity.is_some()
        && windows.iter().any(|w| w.focused);
    let remapping = draft.is_some_and(|d| d.is_listening_for_remap());
    let screen = raw.screen_rect;
    let events = &mut raw.events;
    if !enabled || remapping {
        if menu.dragging {
            // Cancel outside the widget before any real pointer press this frame.
            events.insert(0, click(egui::pos2(-1000.0, -1000.0), false));
        }
        if menu.active
            && !events.iter().any(|e| {
                matches!(
                    e,
                    Event::PointerMoved(_) | Event::PointerButton { pressed: true, .. }
                )
            })
        {
            // The desktop cursor stayed at its real position during gamepad navigation.
            let desktop = windows
                .iter()
                .find(|w| w.focused)
                .and_then(Window::cursor_position)
                .filter(|_| !input.capture_gameplay_input)
                .map(|p| {
                    Event::PointerMoved(egui::pos2(
                        p.x / ctx.zoom_factor(),
                        p.y / ctx.zoom_factor(),
                    ))
                });
            events.push(desktop.unwrap_or(Event::PointerGone));
        }
        *menu = MenuPad::default();
        return;
    }
    if !menu.active {
        events.push(Event::PointerGone);
    }
    menu.active = true;
    menu.style =
        pad.effective_glyph_style(ControllerGlyphStyle::from_cvar(settings.joy.glyph_style));
    let chat = overlays.show_chat_input && !overlays.show_console && !overlays.show_settings;
    let focused = ctx.memory(|m| m.focused());
    let text = focused.filter(|_| ctx.text_edit_focused());
    let keys = &mut buttons.0;
    let dir = menu.direction(keys, time.elapsed_secs_f64());
    let back = keys.just_pressed(Pad::B);
    let start = keys.just_pressed(Pad::Start);
    let released = menu.dragging && !keys.pressed(Pad::A);
    if released {
        if let Some(pos) = menu.pointer {
            events.push(click(pos, false));
        }
        menu.dragging = false;
    }
    if menu.text_target != text {
        menu.text_target = text;
        menu.keyboard = text.is_some() && !menu.dragging;
    }
    if chat || (released && text.is_some()) {
        menu.keyboard = true;
    }
    if !menu.keyboard && text.is_some() && menu.pointer.is_none() && keys.just_pressed(Pad::A) {
        menu.keyboard = true;
        return;
    }
    if menu.keyboard {
        menu.pointer = None;
        events.push(Event::PointerGone);
        // The in-game escape handler must not close a second layer beneath text entry.
        keys.clear_just_pressed(Pad::B);
        keys.clear_just_pressed(Pad::Start);
        if back || start {
            menu.keyboard = false;
            if chat {
                menu.chat_key = Some(if back {
                    ChatKey::Escape
                } else {
                    ChatKey::Enter
                });
            } else if start {
                tap(events, Key::Enter, false);
            }
        } else {
            menu.type_character(keys, dir, chat, events);
        }
        return;
    }
    if back || start {
        if egui::Popup::is_any_open(ctx) || overlays.show_console {
            keys.clear_just_pressed(Pad::B);
            keys.clear_just_pressed(Pad::Start);
            if egui::Popup::is_any_open(ctx) {
                egui::Popup::close_all(ctx);
            } else {
                commands.write(ConsoleCommandEvent("toggleconsole".to_owned()));
            }
        } else {
            tap(events, Key::Escape, false);
        }
        return;
    }

    let bounds = screen.unwrap_or_else(|| ctx.content_rect());
    if !bounds.is_finite() || !bounds.is_positive() {
        return;
    }
    if let Some(pos) = menu.pointer {
        menu.pointer = Some(bounds.clamp(pos));
    }
    let dt = time.delta_secs().min(0.05);
    let movement = stick(pad.processed_left_stick);
    let scroll = stick(pad.processed_right_stick);
    let prev = keys.just_pressed(Pad::LeftShoulder);
    let next = keys.just_pressed(Pad::RightShoulder);
    if !menu.dragging && (dir.is_some() || prev || next) {
        menu.pointer = None;
        events.push(Event::PointerGone);
        let key = match dir {
            _ if focused.is_none() || prev || next => Key::Tab,
            Some(Pad::DpadUp) => Key::ArrowUp,
            Some(Pad::DpadDown) => Key::ArrowDown,
            Some(Pad::DpadLeft) => Key::ArrowLeft,
            _ => Key::ArrowRight,
        };
        tap(events, key, prev && focused.is_some());
        return;
    }
    if movement != egui::Vec2::ZERO || scroll != egui::Vec2::ZERO {
        let origin = menu
            .pointer
            .or_else(|| {
                focused
                    .and_then(|id| ctx.read_response(id))
                    .map(|r| r.rect.center())
            })
            .unwrap_or_else(|| bounds.center());
        let pos = bounds.clamp(origin + movement * (bounds.height() * 1.4 * dt));
        menu.pointer = Some(pos);
        events.push(Event::PointerMoved(pos));
        if scroll != egui::Vec2::ZERO {
            events.push(Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: -scroll * (1100.0 * dt),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
            });
        }
    }
    if keys.just_pressed(Pad::A) {
        if let Some(pos) = menu.pointer {
            events.push(click(pos, true));
            menu.dragging = true;
        } else {
            tap(
                events,
                if focused.is_some() {
                    Key::Space
                } else {
                    Key::Tab
                },
                false,
            );
        }
    }
}

// Two pages cover printable ASCII. Space and backspace have dedicated buttons.
const PAGES: [&[u8; 50]; 2] = [
    b"1234567890qwertyuiopasdfghjkl;zxcvbnm,./-_=+@:#'!?",
    b"!\"#$%&'()*QWERTYUIOPASDFGHJKL:ZXCVBNM<>?[]{}\\|^`~@",
];

impl MenuPad {
    fn type_character(
        &mut self,
        keys: &ButtonInput<Pad>,
        direction: Option<Pad>,
        chat: bool,
        events: &mut Vec<Event>,
    ) {
        let col = self.cell % 10;
        let row = self.cell / 10;
        self.cell = match direction {
            Some(Pad::DpadUp) => (self.cell + 40) % 50,
            Some(Pad::DpadDown) => (self.cell + 10) % 50,
            Some(Pad::DpadLeft) => row * 10 + (col + 9) % 10,
            Some(Pad::DpadRight) => row * 10 + (col + 1) % 10,
            _ => self.cell,
        };
        if keys.just_pressed(Pad::LeftShoulder) {
            self.shifted = !self.shifted;
        }
        if keys.just_pressed(Pad::X) {
            if chat {
                self.chat_key = Some(ChatKey::Backspace);
            } else {
                tap(events, Key::Backspace, false);
            }
        } else if keys.just_pressed(Pad::A) || keys.just_pressed(Pad::RightShoulder) {
            let ch = if keys.just_pressed(Pad::RightShoulder) {
                ' '
            } else {
                char::from(PAGES[usize::from(self.shifted)][self.cell])
            };
            if chat {
                self.chat_key = Some(ChatKey::Character(ch.to_string().into()));
            } else {
                events.push(Event::Text(ch.to_string()));
            }
        }
    }
}

const GOLD: Color32 = Color32::from_rgb(255, 211, 109);
const BLACK: Color32 = Color32::from_rgb(16, 19, 18);

/// Draw a non-interactive layer so hints never capture clicks or steal text focus.
pub(super) fn paint_menu(mut contexts: EguiContexts, menu: Res<MenuPad>) {
    if !menu.active {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let painter = ctx.debug_painter();
    let screen = ctx.content_rect();
    if !screen.is_finite() || !screen.is_positive() {
        return;
    }
    let focus = ctx
        .memory(|m| m.focused())
        .and_then(|id| ctx.read_response(id));
    let cap = |key| menu.style.short_label(key);
    let near_bottom = menu
        .pointer
        .map(|p| p.y)
        .or_else(|| focus.as_ref().map(|r| r.rect.bottom()))
        .is_some_and(|y| y > screen.bottom() - 42.0);
    let mut y = if near_bottom {
        screen.top() + 17.0
    } else {
        screen.bottom() - 17.0
    };
    let hint = if menu.keyboard {
        let size = (screen.width() / 11.0)
            .min(screen.height() / 10.0)
            .min(36.0);
        let height = 5.0 * size;
        let top = if focus
            .as_ref()
            .is_some_and(|r| r.rect.center().y < screen.center().y)
        {
            screen.bottom() - height - 48.0
        } else {
            screen.top() + 12.0
        };
        let origin = egui::pos2(screen.center().x - size * 5.0, top);
        let panel = egui::Rect::from_min_size(origin, egui::vec2(size * 10.0, height));
        painter.rect_filled(panel.expand(5.0), 4.0, BLACK);
        for (index, &byte) in PAGES[usize::from(menu.shifted)].iter().enumerate() {
            let offset = egui::vec2((index % 10) as f32, (index / 10) as f32) * size;
            let rect = egui::Rect::from_min_size(origin + offset, egui::Vec2::splat(size));
            let selected = index == menu.cell;
            painter.rect_filled(
                rect.shrink(1.0),
                2.0,
                if selected {
                    GOLD
                } else {
                    Color32::from_gray(49)
                },
            );
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                char::from(byte).to_string(),
                egui::FontId::monospace(size * 0.55),
                if selected { BLACK } else { Color32::WHITE },
            );
        }
        y = panel.bottom() + 22.0;
        format!(
            "D-pad Move   {} Type   {} Delete   {} Shift   {} Space   {} Done   {} Back",
            cap(Pad::A),
            cap(Pad::X),
            cap(Pad::LeftShoulder),
            cap(Pad::RightShoulder),
            cap(Pad::Start),
            cap(Pad::B)
        )
    } else {
        if let Some(pos) = menu.pointer {
            painter.circle_stroke(pos, 8.0, (4.0, BLACK));
            painter.circle_stroke(pos, 8.0, (2.0, GOLD));
            painter.circle_filled(pos, 2.0, Color32::WHITE);
        } else if let Some(response) = focus {
            painter.rect_stroke(
                response.rect.expand(2.0),
                2.0,
                (2.0, GOLD),
                egui::StrokeKind::Outside,
            );
        }
        format!(
            "D-pad Navigate   {} / {} Cycle   Left stick Point   Right stick Scroll   {} Select   {} Back",
            cap(Pad::LeftShoulder),
            cap(Pad::RightShoulder),
            cap(Pad::A),
            cap(Pad::B)
        )
    };
    let font = egui::FontId::monospace((screen.width() / (hint.len() as f32 * 0.66)).min(13.0));
    let line = painter.layout_no_wrap(hint, font, GOLD);
    let rect = egui::Rect::from_center_size(egui::pos2(screen.center().x, y), line.size());
    painter.rect_filled(rect.expand2(egui::vec2(8.0, 4.0)), 3.0, BLACK);
    painter.galley(rect.min, line, GOLD);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpad_waits_before_repeating_and_stops_on_release() {
        let mut keys = ButtonInput::default();
        let mut menu = MenuPad::default();
        keys.press(Pad::DpadDown);
        assert_eq!(menu.direction(&keys, 0.0), Some(Pad::DpadDown));
        keys.clear();
        assert_eq!(menu.direction(&keys, 0.2), None);
        assert_eq!(menu.direction(&keys, 0.37), Some(Pad::DpadDown));
        assert_eq!(menu.direction(&keys, 0.40), None);
        keys.release_all();
        assert_eq!(menu.direction(&keys, 0.6), None);
    }

    #[test]
    fn keyboard_wraps_and_sends_text_only_to_its_target() {
        let mut menu = MenuPad::default();
        let mut keys = ButtonInput::default();
        let mut events = Vec::new();
        keys.press(Pad::A);
        menu.type_character(&keys, Some(Pad::DpadLeft), false, &mut events);
        assert_eq!(events, vec![Event::Text("0".to_owned())]);
        assert!(menu.chat_key.is_none());
        keys.press(Pad::LeftShoulder);
        menu.type_character(&keys, Some(Pad::DpadUp), true, &mut events);
        assert_eq!(menu.chat_key, Some(ChatKey::Character("@".into())));
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn navigation_never_leaves_an_egui_key_held() {
        let mut events = Vec::new();
        tap(&mut events, Key::Tab, true);
        assert!(matches!(events.as_slice(), [
            Event::Key { key: Key::Tab, pressed: true, modifiers, .. },
            Event::Key { key: Key::Tab, pressed: false, .. }
        ] if modifiers.shift));
        assert_eq!(stick([0.04, -0.03]), egui::Vec2::ZERO);
        assert_eq!(stick([f32::NAN, 1.0]), egui::Vec2::ZERO);
    }
}
