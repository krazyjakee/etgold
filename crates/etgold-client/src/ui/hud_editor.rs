//! In-game HUD editor (`edithud`, Issue #103; ET:Legacy `cg_hud_editor.c`).
//!
//! Draws every component of the active HUD as a draggable outline over the live HUD and a
//! side panel to pick the HUD (`cg_altHud`), clone / rename / delete / save user HUDs and edit
//! the selected component (visibility, rect, anchors, parent, scale, style, colours). Editing
//! a built-in HUD clones it into a user HUD first. Arrow keys nudge the selection (Shift = 10).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::input::InputState;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::hud_layout::{AnchorPoint, HudComponent, HudLayout, save_huds};
use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::virtual_screen::VirtualScreen;

/// Editor UI state.
#[derive(Resource, Debug, Default)]
pub struct HudEditorState {
    /// Selected component.
    pub selected: Option<String>,
    /// Also outline hidden components.
    pub show_hidden: bool,
    /// Rename buffer.
    pub rename: String,
}

/// Releases the mouse to the UI while the editor is open (runs after the input sync).
pub fn release_cursor_while_editing_system(
    screen: Res<State<UiScreen>>,
    layout: Res<HudLayout>,
    mut input: ResMut<InputState>,
) {
    if layout.editing && *screen.get() == UiScreen::InGame && input.capture_gameplay_input {
        input.capture_gameplay_input = false;
    }
}

/// Clones a built-in HUD before the first edit and keeps `cg_altHud` pointing at it.
fn edit_component(
    layout: &mut HudLayout,
    cvars: &mut CvarStore,
    name: &str,
    f: impl FnOnce(&mut HudComponent),
) {
    if let Some(new_name) = layout.ensure_editable() {
        let _ = cvars.0.set("cg_altHud", &new_name);
    }
    if let Some(c) = layout.component_mut(name) {
        f(c);
    }
}

/// Applies new anchors / parent while keeping the component's absolute rectangle.
fn rebase_component(layout: &mut HudLayout, cvars: &mut CvarStore, name: &str, new: &HudComponent) {
    let Some(abs) = layout.placement(name).map(|p| p.anchor.rect) else {
        return;
    };
    edit_component(layout, cvars, name, |c| {
        c.anchor = new.anchor;
        c.parent_anchor = new.parent_anchor;
        c.parent.clone_from(&new.parent);
    });
    let parent = layout.parent_rect(name);
    if let Some(c) = layout.component_mut(name) {
        c.rebase(abs, parent);
    }
}

fn rgba_edit(ui: &mut egui::Ui, label: &str, color: &mut [f32; 4]) {
    ui.label(label);
    ui.color_edit_button_rgba_unmultiplied(color);
    ui.end_row();
}

/// Renders the editor overlay and panel.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn render_hud_editor_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    hud: Res<HudViewModel>,
    mut layout: ResMut<HudLayout>,
    mut state: ResMut<HudEditorState>,
    mut cvars: ResMut<CvarStore>,
    mut print: MessageWriter<ConsolePrintEvent>,
) {
    if !layout.editing || *screen.get() != UiScreen::InGame {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let vs = VirtualScreen::new(content.width(), content.height(), hud.hud_scale);
    let gold = egui::Color32::from_rgb(222, 184, 74);
    let dim = egui::Color32::from_rgba_unmultiplied(160, 160, 160, 120);

    // --- Canvas: outlines + drag ----------------------------------------------------------
    let mut boxes: Vec<(String, egui::Rect, bool)> = layout
        .active_hud()
        .components
        .keys()
        .filter_map(|name| {
            let p = layout.placement(name)?;
            if !p.component.visible && !state.show_hidden {
                return None;
            }
            let r = vs.to_screen(p.anchor.rect, p.anchor.h, p.anchor.v);
            let rect = egui::Rect::from_min_size(
                content.min + egui::vec2(r.x, r.y),
                egui::vec2(r.w.max(4.0), r.h.max(4.0)),
            );
            Some((name.clone(), rect, p.component.visible))
        })
        .collect();
    // Small components last so they win the hit test over large ones.
    boxes.sort_by(|a, b| b.1.area().total_cmp(&a.1.area()));

    let mut drag: Option<(String, egui::Vec2)> = None;
    egui::Area::new(egui::Id::new("etgold_hud_editor_canvas"))
        .fixed_pos(content.min)
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            ui.set_min_size(content.size());
            let painter = ui.painter().clone();
            for (name, rect, visible) in &boxes {
                let selected = state.selected.as_deref() == Some(name.as_str());
                let resp = ui.interact(
                    *rect,
                    ui.id().with(name.as_str()),
                    egui::Sense::click_and_drag(),
                );
                if resp.clicked() || resp.drag_started() {
                    state.selected = Some(name.clone());
                }
                if resp.dragged() {
                    drag = Some((name.clone(), resp.drag_delta()));
                }
                let color = if selected {
                    egui::Color32::from_rgb(255, 80, 80)
                } else if *visible {
                    gold
                } else {
                    dim
                };
                let fill = if resp.hovered() || selected {
                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, 24)
                } else {
                    egui::Color32::TRANSPARENT
                };
                painter.rect_filled(*rect, 0.0, fill);
                painter.rect_stroke(
                    *rect,
                    0.0,
                    egui::Stroke::new(if selected { 2.0 } else { 1.0 }, color),
                    egui::StrokeKind::Inside,
                );
                if selected || resp.hovered() {
                    painter.text(
                        rect.left_top() + egui::vec2(2.0, 1.0),
                        egui::Align2::LEFT_TOP,
                        name,
                        egui::FontId::proportional(11.0),
                        color,
                    );
                }
            }
        });

    // Arrow-key nudging of the selection.
    let mut nudge = egui::Vec2::ZERO;
    if !ctx.egui_wants_keyboard_input() && state.selected.is_some() {
        ctx.input(|i| {
            let step = if i.modifiers.shift { 10.0 } else { 1.0 };
            if i.key_pressed(egui::Key::ArrowLeft) {
                nudge.x -= step;
            }
            if i.key_pressed(egui::Key::ArrowRight) {
                nudge.x += step;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                nudge.y -= step;
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                nudge.y += step;
            }
        });
    }
    let scale = vs.scale.max(f32::EPSILON);
    let movement = drag.map(|(name, d)| (name, d / scale)).or_else(|| {
        (nudge != egui::Vec2::ZERO).then(|| (state.selected.clone().unwrap_or_default(), nudge))
    });
    if let Some((name, d)) = movement
        && d != egui::Vec2::ZERO
    {
        edit_component(&mut layout, &mut cvars, &name, |c| {
            c.rect.x += d.x;
            c.rect.y += d.y;
        });
    }

    // --- Side panel -------------------------------------------------------------------------
    let mut close = false;
    let mut save = false;
    egui::Window::new("HUD Editor")
        .default_pos(content.min + egui::vec2(content.width() * 0.5 - 170.0, 40.0))
        .default_width(340.0)
        .resizable(true)
        .show(ctx, |ui| {
            let active_name = layout.active_hud().name.clone();
            ui.horizontal(|ui| {
                ui.label("HUD:");
                egui::ComboBox::from_id_salt("etgold_hud_select")
                    .selected_text(active_name.as_str())
                    .show_ui(ui, |ui| {
                        let names: Vec<(usize, String, bool)> = layout
                            .huds
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, h.name.clone(), h.builtin))
                            .collect();
                        for (i, name, builtin) in names {
                            let label = if builtin {
                                format!("{i}: {name}")
                            } else {
                                format!("{i}: {name} *")
                            };
                            if ui.selectable_label(i == layout.active, label).clicked() {
                                let value = if i == 0 { "0".to_owned() } else { name };
                                let _ = cvars.0.set("cg_altHud", &value);
                                layout.select(&value);
                                state.rename.clear();
                            }
                        }
                    });
            });
            let builtin = layout.active_hud().builtin;
            ui.horizontal(|ui| {
                if ui.button("Clone").clicked() {
                    let name = layout.clone_active();
                    let _ = cvars.0.set("cg_altHud", &name);
                    state.rename.clear();
                }
                if ui
                    .add_enabled(!builtin, egui::Button::new("Delete"))
                    .clicked()
                {
                    let idx = layout.active;
                    layout.huds.remove(idx);
                    layout.active = 0;
                    layout.dirty = true;
                    state.rename.clear();
                    let _ = cvars.0.set("cg_altHud", "0");
                }
                if ui.button("Save").clicked() {
                    save = true;
                }
                if ui.button("Close").clicked() {
                    close = true;
                }
                if layout.dirty {
                    ui.colored_label(gold, "unsaved");
                }
            });
            if !builtin {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    if state.rename.is_empty() {
                        state.rename.clone_from(&active_name);
                    }
                    let resp = ui.text_edit_singleline(&mut state.rename);
                    let wanted = state.rename.trim().to_owned();
                    if resp.lost_focus()
                        && !wanted.is_empty()
                        && wanted != active_name
                        && !layout
                            .huds
                            .iter()
                            .any(|h| h.name.eq_ignore_ascii_case(&wanted))
                    {
                        let idx = layout.active;
                        layout.huds[idx].name.clone_from(&wanted);
                        layout.dirty = true;
                        let _ = cvars.0.set("cg_altHud", &wanted);
                    }
                });
            } else {
                state.rename.clear();
                ui.small("Built-in HUD: the first edit creates a copy.");
            }
            ui.checkbox(&mut state.show_hidden, "Show hidden components");
            ui.separator();

            let names: Vec<(String, bool)> = layout
                .active_hud()
                .components
                .iter()
                .map(|(n, c)| (n.clone(), c.visible))
                .collect();
            egui::ScrollArea::vertical()
                .id_salt("etgold_hud_components")
                .max_height(180.0)
                .show(ui, |ui| {
                    for (name, visible) in names {
                        ui.horizontal(|ui| {
                            let mut v = visible;
                            if ui.checkbox(&mut v, "").changed() {
                                edit_component(&mut layout, &mut cvars, &name, |c| c.visible = v);
                            }
                            let selected = state.selected.as_deref() == Some(name.as_str());
                            if ui.selectable_label(selected, name.as_str()).clicked() {
                                state.selected = Some(name.clone());
                            }
                        });
                    }
                });
            ui.separator();

            let Some(name) = state.selected.clone() else {
                ui.label("Click a component to edit it.");
                return;
            };
            let Some(original) = layout.active_hud().components.get(&name).cloned() else {
                return;
            };
            let mut c = original.clone();
            ui.strong(name.as_str());
            egui::Grid::new("etgold_hud_component_grid")
                .num_columns(2)
                .show(ui, |ui| {
                    ui.label("Visible");
                    ui.checkbox(&mut c.visible, "");
                    ui.end_row();
                    ui.label("X / Y");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut c.rect.x).speed(0.5));
                        ui.add(egui::DragValue::new(&mut c.rect.y).speed(0.5));
                    });
                    ui.end_row();
                    ui.label("W / H");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut c.rect.w)
                                .speed(0.5)
                                .range(1.0..=640.0),
                        );
                        ui.add(
                            egui::DragValue::new(&mut c.rect.h)
                                .speed(0.5)
                                .range(1.0..=480.0),
                        );
                    });
                    ui.end_row();
                    for (label, point) in [
                        ("Anchor", &mut c.anchor),
                        ("Parent anchor", &mut c.parent_anchor),
                    ] {
                        ui.label(label);
                        egui::ComboBox::from_id_salt(("etgold_hud_anchor", label))
                            .selected_text(point.label())
                            .show_ui(ui, |ui| {
                                for p in AnchorPoint::ALL {
                                    ui.selectable_value(point, p, p.label());
                                }
                            });
                        ui.end_row();
                    }
                    ui.label("Parent");
                    egui::ComboBox::from_id_salt("etgold_hud_parent")
                        .selected_text(c.parent.as_deref().unwrap_or("screen"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.parent, None, "screen");
                            for other in layout.active_hud().components.keys() {
                                if *other != name {
                                    ui.selectable_value(
                                        &mut c.parent,
                                        Some(other.clone()),
                                        other.as_str(),
                                    );
                                }
                            }
                        });
                    ui.end_row();
                    ui.label("Scale %");
                    ui.add(
                        egui::DragValue::new(&mut c.scale)
                            .speed(1.0)
                            .range(10.0..=400.0),
                    );
                    ui.end_row();
                    ui.label("Style");
                    ui.add(egui::DragValue::new(&mut c.style));
                    ui.end_row();
                    rgba_edit(ui, "Main colour", &mut c.main_color);
                    rgba_edit(ui, "Secondary colour", &mut c.secondary_color);
                    ui.label("Background");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut c.show_background, "");
                        ui.color_edit_button_rgba_unmultiplied(&mut c.background_color);
                    });
                    ui.end_row();
                    ui.label("Border");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut c.show_border, "");
                        ui.color_edit_button_rgba_unmultiplied(&mut c.border_color);
                    });
                    ui.end_row();
                });
            let reset = ui.button("Reset to stock").clicked();
            if reset {
                if let Some(stock) = crate::ui::hud_layout::stock_components().remove(&name) {
                    edit_component(&mut layout, &mut cvars, &name, |comp| *comp = stock);
                }
            } else if c != original {
                let anchors_changed = c.anchor != original.anchor
                    || c.parent_anchor != original.parent_anchor
                    || c.parent != original.parent;
                if anchors_changed {
                    rebase_component(&mut layout, &mut cvars, &name, &c);
                } else {
                    edit_component(&mut layout, &mut cvars, &name, |comp| *comp = c);
                }
            }
        });

    if save || (close && layout.dirty) {
        let msg = match save_huds(&mut layout, &cvars.0) {
            Ok(path) => format!("Saved HUDs to {}", path.display()),
            Err(err) => format!("^1Failed to save HUDs: {err}"),
        };
        print.write(ConsolePrintEvent(msg));
    }
    if close {
        layout.editing = false;
    }
}

/// `edithud` editor plugin (the cursor release system is ordered in [`crate::ui::EtUiPlugin`]).
pub struct HudEditorPlugin;

impl Plugin for HudEditorPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<HudEditorState>()
            .add_systems(bevy_egui::EguiPrimaryContextPass, render_hud_editor_system);
    }
}
