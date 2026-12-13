//! ET:Legacy framed window chrome, metallic bevels/rivets, olive-slate titlebars, subwindows,
//! modal scrims, dividers, and section headers.

use bevy_egui::egui;

use super::egui_colors;

/// Square panel frame with a 1px border: the base of every ET menu / subwindow frame.
pub fn et_box_frame(
    fill: egui::Color32,
    border: egui::Color32,
    margin: egui::Margin,
) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, border))
        .inner_margin(margin)
}

/// Sharp-bordered translucent ET:Legacy front-end menu window frame (`WINDOW_FUI`).
pub fn et_menu_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_WINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(6),
    )
}

/// Sharp-bordered dark ET:Legacy in-game menu / overlay frame (`WINDOW_INGAME`).
pub fn et_ingame_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_WINDOW_INGAME_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(6),
    )
}

/// Sharp-bordered ET:Legacy `SUBWINDOW` container frame.
pub fn et_subwindow_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_SUBWINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(4),
    )
}

/// Brushed metallic olive-steel chassis frame matching original W:ET Limbo & Loading screens.
pub fn et_limbo_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_LIMBO_CHASSIS)
        .stroke(egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(8))
}

/// Recessed dark gunmetal sub-plate inside the Limbo / Loading metallic dossier chassis.
pub fn et_dossier_plate_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_LIMBO_PLATE,
        egui_colors::ET_LIMBO_BEVEL_DARK,
        egui::Margin::same(6),
    )
}

/// Warm aged dossier parchment container (`#b2a492`) with dark inset frame for Limbo objectives,
/// player nameplate, and connecting/loading status logs.
pub fn et_parchment_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_PARCHMENT_BG)
        .stroke(egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(7, 5))
}

/// Paints a classic W:ET 3D metallic steel bevel (top/left highlight, bottom/right shadow) and
/// optional corner screw rivets inside `rect`.
pub fn paint_bevel_and_rivets(painter: &egui::Painter, rect: egui::Rect, rivets: bool) {
    let light = egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_LIGHT);
    let dark = egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_DARK);
    let r = rect.shrink(1.0);
    painter.line_segment([r.left_top(), r.right_top()], light);
    painter.line_segment([r.left_top(), r.left_bottom()], light);
    painter.line_segment([r.left_bottom(), r.right_bottom()], dark);
    painter.line_segment([r.right_top(), r.right_bottom()], dark);
    if rivets && r.width() > 32.0 && r.height() > 20.0 {
        let inset = 5.0;
        for pos in [
            egui::pos2(r.left() + inset, r.top() + inset),
            egui::pos2(r.right() - inset, r.top() + inset),
            egui::pos2(r.left() + inset, r.bottom() - inset),
            egui::pos2(r.right() - inset, r.bottom() - inset),
        ] {
            painter.circle_filled(pos, 2.3, egui_colors::ET_LIMBO_BEVEL_DARK);
            painter.circle_filled(
                pos - egui::vec2(0.5, 0.5),
                1.3,
                egui_colors::ET_LIMBO_BEVEL_LIGHT,
            );
        }
    }
}

/// Paints an ET:Legacy olive-slate horizontal gradient titlebar (`titlebar` + `titlebargradient`)
/// inside `rect`.
pub fn paint_et_titlebar_bg(painter: &egui::Painter, rect: egui::Rect, solid_fraction: f32) {
    let frac = solid_fraction.clamp(0.05, 0.95);
    let split_x = rect.left() + rect.width() * frac;
    let solid_rect = egui::Rect::from_min_max(rect.min, egui::pos2(split_x, rect.bottom()));
    painter.rect_filled(
        solid_rect,
        egui::CornerRadius::ZERO,
        egui_colors::ET_HEADER_OLIVE,
    );

    let grad_rect = egui::Rect::from_min_max(egui::pos2(split_x, rect.top()), rect.max);
    let mut mesh = egui::Mesh::default();
    let base = mesh.vertices.len() as u32;
    let uv = egui::pos2(0.0, 0.0);
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.left_top(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.right_top(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE_FADE,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.right_bottom(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE_FADE,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.left_bottom(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE,
    });
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    painter.add(egui::Shape::mesh(mesh));
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_TITLE_BORDER),
        egui::StrokeKind::Inside,
    );
}

/// Draws a full-width ET:Legacy `WINDOW` titlebar (`26px` tall) with optional right-aligned items.
pub fn et_titlebar(ui: &mut egui::Ui, title: &str, right_content: impl FnOnce(&mut egui::Ui)) {
    let height = 26.0;
    let width = ui.available_width().max(60.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    paint_et_titlebar_bg(ui.painter(), rect, 0.35);

    let inner = rect.shrink2(egui::vec2(6.0, 2.0));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
    let title_resp = left_ui.add(
        egui::Label::new(
            egui::RichText::new(title)
                .size(15.0)
                .strong()
                .color(egui_colors::ET_TEXT_HEADER),
        )
        .truncate(),
    );

    let right_min_x = (title_resp.rect.right() + 8.0).min(inner.right());
    if right_min_x < inner.right() {
        let right_rect = egui::Rect::from_min_max(egui::pos2(right_min_x, inner.top()), inner.max);
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
        right_content(&mut right_ui);
    }
}

/// Draws a compact W:ET / ET:Legacy header strip (`21px` tall) for the top-left main menu box.
pub fn et_compact_titlebar(
    ui: &mut egui::Ui,
    title: &str,
    right_content: impl FnOnce(&mut egui::Ui),
) {
    let height = 21.0;
    let width = ui.available_width().max(60.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    paint_et_titlebar_bg(ui.painter(), rect, 0.42);

    let inner = rect.shrink2(egui::vec2(5.0, 1.0));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
    let title_resp = left_ui.add(
        egui::Label::new(
            egui::RichText::new(title)
                .size(13.0)
                .strong()
                .color(egui_colors::ET_TEXT_HEADER),
        )
        .truncate(),
    );

    let right_min_x = (title_resp.rect.right() + 6.0).min(inner.right());
    if right_min_x < inner.right() {
        let right_rect = egui::Rect::from_min_max(egui::pos2(right_min_x, inner.top()), inner.max);
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
        right_content(&mut right_ui);
    }
}

/// Draws an ET:Legacy `SUBWINDOW` box with its compact olive-slate header strip (`18px`) and
/// optional right-aligned header controls (e.g. `RESET` or `REFRESH`).
pub fn et_subwindow_with_header(
    ui: &mut egui::Ui,
    title: &str,
    header_right: impl FnOnce(&mut egui::Ui),
    add_body: impl FnOnce(&mut egui::Ui),
) {
    et_subwindow_frame().show(ui, |ui| {
        let width = ui.available_width().max(40.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 19.0), egui::Sense::hover());
        paint_et_titlebar_bg(ui.painter(), rect, 0.45);
        let inner = rect.shrink2(egui::vec2(5.0, 1.0));
        let mut left_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        left_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
        let title_resp = left_ui.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .size(11.5)
                    .strong()
                    .color(egui_colors::ET_TEXT_HEADER),
            )
            .truncate(),
        );

        let right_min_x = (title_resp.rect.right() + 8.0).min(inner.right());
        if right_min_x < inner.right() {
            let right_rect =
                egui::Rect::from_min_max(egui::pos2(right_min_x, inner.top()), inner.max);
            let mut right_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(right_rect)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
            header_right(&mut right_ui);
        }
        ui.add_space(4.0);
        ui.set_max_width(width);
        add_body(ui);
    });
}

/// Draws an ET:Legacy `SUBWINDOW` box with a plain titlebar and body.
pub fn et_subwindow(ui: &mut egui::Ui, title: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    et_subwindow_with_header(ui, title, |_| {}, add_body);
}

/// Draws a full-viewport translucent W:ET backdrop scrim behind centered modals so dialogs have
/// crisp visual separation and pointer events do not leak into controls underneath.
pub fn et_modal_scrim(ctx: &egui::Context, id: impl std::hash::Hash + std::fmt::Debug) {
    let screen_rect = ctx.content_rect();
    egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Middle)
        .fixed_pos(screen_rect.min)
        .interactable(true)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen_rect.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_MODAL_SCRIM);
        });
}

/// Draws a subtle horizontal hairline divider separating menu button groups.
pub fn et_menu_divider(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let width = ui.available_width().max(24.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_DIVIDER);
    ui.add_space(4.0);
}

/// Draws a compact uppercase W:ET group label inside stacked menus.
pub fn et_section_label(ui: &mut egui::Ui, label: &str) {
    ui.add_space(3.0);
    ui.label(
        egui::RichText::new(label)
            .monospace()
            .size(9.5)
            .strong()
            .color(egui_colors::TEXT_MUTED),
    );
    ui.add_space(1.0);
}
