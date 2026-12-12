//! Join-flow window shell: layout constants, step progress bar, icon cache and shared widgets.

use super::*;

/// Minimum outer width of the guided Join Match modal (divides cleanly into 2, 3, and 4 columns).
pub(super) const JOIN_FLOW_MIN_WIDTH: f32 = 522.0;
/// Maximum outer width of the guided Join Match modal (divides cleanly into 2, 3, and 4 columns).
pub(super) const JOIN_FLOW_MAX_WIDTH: f32 = 738.0;
/// Horizontal padding consumed by `et_ingame_frame()` (`Margin::same(6)` -> 6px left + 6px right).
pub(super) const JOIN_FLOW_WINDOW_INSET: f32 = 12.0;
/// Fixed column count for primary and secondary weapon cards so every class shares one grid.
pub(super) const WEAPON_GRID_COLS: usize = 3;
/// Uniform gap between cards in the team and weapon grids.
pub(super) const CARD_GRID_GAP: f32 = 8.0;
/// Uniform height of Step 1 team cards.
pub(super) const TEAM_CARD_HEIGHT: f32 = 158.0;
/// Uniform height of Step 2 class rows.
pub(super) const CLASS_ROW_HEIGHT: f32 = 48.0;
/// Uniform height of Step 3 primary weapon cards across all classes.
pub(super) const PRIMARY_CARD_HEIGHT: f32 = 88.0;
/// Uniform height of Step 3 secondary weapon cards across all classes.
pub(super) const SECONDARY_CARD_HEIGHT: f32 = 52.0;
/// Uniform height of top step progress chips.
pub(super) const STEP_CHIP_HEIGHT: f32 = 24.0;
/// Uniform height of footer navigation buttons across all steps.
pub(super) const FOOTER_BUTTON_HEIGHT: f32 = 28.0;

/// Computes a uniform integer-pixel card width for `cols` equal columns with `gap` spacing inside
/// `available_width`, guaranteed never to overflow `available_width`.
#[must_use]
pub(super) fn fixed_grid_card_width(available_width: f32, cols: usize, gap: f32) -> f32 {
    let cols_f = cols.max(1) as f32;
    let total_gap = gap * (cols.saturating_sub(1) as f32);
    ((available_width - total_gap) / cols_f).floor().max(1.0)
}

/// Invalidating cache key for VFS icons registered by [`render_join_flow_system`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JoinFlowIconsKey {
    has_ui_images: bool,
    server_game: ServerGame,
    selected_team: Team,
    selected_class: PlayerClass,
    selected_weapon: String,
}

/// Per-frame egui texture cache for the guided join flow.
#[derive(Default)]
pub struct JoinFlowCache {
    icons: LimboIcons,
    icons_key: Option<JoinFlowIconsKey>,
}

/// Renders the guided 4-step match join flow overlay (`EguiPrimaryContextPass`).
#[allow(clippy::too_many_arguments)]
pub fn render_join_flow_system(
    mut contexts: EguiContexts,
    time: Res<Time<Real>>,
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut limbo: ResMut<LimboViewModel>,
    mut join_flow: ResMut<JoinFlowState>,
    mut actions: MessageWriter<LimboActionEvent>,
    session: Option<Res<ClientGameSession>>,
    frame: Option<Res<LiveFrame>>,
    ui_images: Option<Res<UiVfsImages>>,
    ingame_menu: Option<Res<IngameMenuState>>,
    debriefing: Option<Res<DebriefingState>>,
    mut cache: Local<JoinFlowCache>,
) {
    if ui_images.as_ref().is_some_and(|u| u.is_changed()) {
        cache.icons_key = None;
    }
    if *screen.get() != UiScreen::InGame
        || !join_flow.open
        || overlays.show_limbo
        || overlays.show_settings
        || overlays.show_console
        || ingame_menu.as_deref().is_some_and(|m| m.open)
        || debriefing.as_deref().is_some_and(|d| d.show)
    {
        return;
    }

    let has_ui_images = ui_images.is_some();
    let icons_stale = cache.icons_key.as_ref().is_none_or(|k| {
        k.has_ui_images != has_ui_images
            || k.server_game != limbo.server_game
            || k.selected_team != limbo.selected_team
            || k.selected_class != limbo.selected_class
            || k.selected_weapon != limbo.selected_weapon
    });
    if icons_stale {
        cache.icons = ui_images
            .as_deref()
            .map(|imgs| LimboIcons::register(&mut contexts, imgs, &limbo))
            .unwrap_or_default();
        cache.icons_key = Some(JoinFlowIconsKey {
            has_ui_images,
            server_game: limbo.server_game,
            selected_team: limbo.selected_team,
            selected_class: limbo.selected_class,
            selected_weapon: limbo.selected_weapon.clone(),
        });
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    if !ingame_menu
        .as_ref()
        .is_some_and(|m| m.escape_consumed_this_frame)
        && ctx.input(|i| i.key_pressed(egui::Key::Escape))
    {
        if join_flow.step.prev().is_none() {
            join_flow.close();
            overlays.show_join_flow = false;
            return;
        }
        join_flow.go_back();
    }

    let cgame_state = session.as_deref().map(|s| &s.cgame.state);
    let (toggles, force_balance) = session
        .as_deref()
        .map_or((0, false), live_server_toggles_and_balance);
    let team_avail = cgame_state
        .map(|s| TeamJoinAvailability::compute(s, toggles, force_balance))
        .unwrap_or_default();
    let limbo_avail = cgame_state.map(|s| LimboAvailability::compute(s, &limbo));
    let skills: &[u8] = cgame_state
        .and_then(CGameState::local_player)
        .map_or(&[], |p| p.skill_levels.as_slice());
    let current_server_team = cgame_state
        .and_then(CGameState::local_player)
        .map(|p| ui_team(p.team));
    let map_name = cgame_state
        .map(|s| s.match_info.map_name.as_str())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| (!limbo.map_name.trim().is_empty()).then_some(limbo.map_name.as_str()))
        .unwrap_or("MATCH")
        .to_ascii_uppercase();
    let cg_time_ms = frame
        .as_deref()
        .map(|f| f.cg_time_ms)
        .or_else(|| cgame_state.map(|s| s.server_time_ms))
        .unwrap_or(0);
    let interrupted = frame.as_deref().is_some_and(|f| f.interrupted);
    let now_secs = time.elapsed_secs_f64();

    let icons = &cache.icons;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x * 0.72)
        .clamp(JOIN_FLOW_MIN_WIDTH, JOIN_FLOW_MAX_WIDTH)
        .floor();
    let content_w = win_w - JOIN_FLOW_WINDOW_INSET;
    let mut open_classic_limbo = false;
    let mut emit_confirm = false;

    egui::Window::new(tr("JOIN MATCH"))
        .id(egui::Id::new("etgold_join_flow"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_width(win_w)
        .min_width(win_w)
        .max_width(win_w)
        .show(ctx, |ui| {
            ui.set_width(content_w);
            ui.set_max_width(content_w);
            et_titlebar(ui, &tr("JOIN MATCH"), |ui| {
                if et_button(ui, &tr("LIMBO & MAP"), egui::vec2(104.0, 18.0)).clicked() {
                    open_classic_limbo = true;
                }
                ui.label(egui::RichText::new("|").color(egui_colors::ET_BORDER));
                ui.label(
                    egui::RichText::new(tr_fmt("OPERATION: %s", &[&map_name]))
                        .size(11.5)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
            });
            ui.add_space(6.0);

            render_step_progress_bar(ui, &mut join_flow);
            ui.add_space(6.0);

            match join_flow.step {
                JoinStep::Team => {
                    if render_step_team(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        &team_avail,
                        current_server_team,
                    ) {
                        emit_confirm = true;
                    }
                }
                JoinStep::Class => {
                    render_step_class(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        limbo_avail.as_ref(),
                        &team_avail,
                    );
                }
                JoinStep::Weapon => {
                    render_step_weapon(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        skills,
                        &team_avail,
                    );
                }
                JoinStep::Deploy => {
                    if render_step_deploy(
                        ui,
                        &mut join_flow,
                        &mut limbo,
                        icons,
                        cgame_state,
                        skills,
                        &team_avail,
                        cg_time_ms,
                        interrupted,
                        now_secs,
                    ) {
                        emit_confirm = true;
                    }
                }
            }
        });

    if emit_confirm {
        actions.write(LimboActionEvent::ConfirmAndClose);
    }
    if open_classic_limbo {
        join_flow.close();
        overlays.show_join_flow = false;
        overlays.show_limbo = true;
    } else {
        overlays.show_join_flow = join_flow.open;
    }
}

/// Top 4-step breadcrumb strip (`1. TEAM > 2. CLASS > 3. WEAPON > 4. DEPLOY`).
pub(super) fn render_step_progress_bar(ui: &mut egui::Ui, join_flow: &mut JoinFlowState) {
    let active_num = join_flow.step.number();
    let gap = 6.0;
    let chip_w = fixed_grid_card_width(ui.available_width(), JoinStep::ALL.len(), gap);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for step in JoinStep::ALL {
            let num = step.number();
            let is_active = step == join_flow.step;
            let is_done = num < active_num;
            let fill = if is_active {
                egui_colors::ET_BUTTON_PRIMARY
            } else if is_done {
                egui_colors::ET_HEADER_OLIVE
            } else {
                egui_colors::ET_TAB_BG
            };
            let stroke = if is_active {
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD)
            } else if is_done {
                egui::Stroke::new(1.0, egui_colors::ACCENT_COMPATIBLE)
            } else {
                egui::Stroke::new(1.0, egui_colors::ET_BORDER)
            };
            let text_color = if is_active {
                egui_colors::ACCENT_GOLD
            } else if is_done {
                egui_colors::TEXT_PARCHMENT
            } else {
                egui_colors::TEXT_MUTED
            };

            let sense = if is_done {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(chip_w, STEP_CHIP_HEIGHT), sense);
            let painter = ui.painter();
            painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
            painter.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                if is_done && resp.hovered() {
                    egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD)
                } else {
                    stroke
                },
                egui::StrokeKind::Inside,
            );

            let label = format!("{num}. {}", tr(step.label()));
            let galley =
                painter.layout_no_wrap(label, egui::FontId::proportional(11.0), text_color);
            let text_w = galley.size().x;
            let text_h = galley.size().y;
            let check_w = if is_done { 10.0 } else { 0.0 };
            let check_gap = if is_done { 5.0 } else { 0.0 };
            let total_w = text_w + check_gap + check_w;
            let start_x = rect.center().x - total_w * 0.5;
            let text_pos = egui::pos2(start_x, rect.center().y - text_h * 0.5);
            painter.galley(text_pos, galley, text_color);
            if is_done {
                // Bundled Noto Sans lacks the Unicode checkmark glyph, so draw a crisp vector tick.
                let cx = start_x + text_w + check_gap;
                let cy = rect.center().y;
                let check_stroke = egui::Stroke::new(1.6, egui_colors::ACCENT_COMPATIBLE);
                let p1 = egui::pos2(cx + 1.0, cy + 0.5);
                let p2 = egui::pos2(cx + 3.8, cy + 3.5);
                let p3 = egui::pos2(cx + 9.0, cy - 3.5);
                painter.line_segment([p1, p2], check_stroke);
                painter.line_segment([p2, p3], check_stroke);
            }

            if is_done {
                wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
                if resp.clicked() {
                    join_flow.go_to_step(step);
                }
            }
        }
    });
}

pub(super) fn render_selected_team_strip(
    ui: &mut egui::Ui,
    team: Team,
    class: Option<PlayerClass>,
    icons: &LimboIcons,
) {
    et_box_frame(
        egui_colors::ET_TAB_BG,
        egui_colors::ET_BORDER,
        egui::Margin::symmetric(8, 4),
    )
    .show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(20.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(tr("SELECTED:"))
                    .size(10.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            if let Some((tex, nat)) = icons.team_flag(team) {
                let sz = fit_image_size(nat, egui::vec2(24.0, 16.0));
                ui.add(egui::Image::new(egui::load::SizedTexture::new(tex, sz)));
            }
            ui.label(
                egui::RichText::new(tr(team.label()).to_uppercase())
                    .size(11.5)
                    .strong()
                    .color(team_egui_color(team)),
            );
            if let Some(c) = class {
                ui.label(egui::RichText::new("•").color(egui_colors::ET_BORDER));
                if let Some((tex, _)) = icons.class_icon(c) {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        tex,
                        egui::vec2(18.0, 18.0),
                    )));
                } else {
                    ui.label(
                        egui::RichText::new(class_fallback_badge(c))
                            .monospace()
                            .size(11.0)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                }
                ui.label(
                    egui::RichText::new(tr(c.label()))
                        .size(11.5)
                        .strong()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            }
        });
    });
}

pub(super) fn paint_team_flag_in_slot(
    painter: &egui::Painter,
    slot: egui::Rect,
    icons: &LimboIcons,
    team: Team,
    max_size: egui::Vec2,
    accent: egui::Color32,
    muted: bool,
) {
    let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some((tex, nat)) = icons.team_flag(team) {
        let sz = fit_image_size(nat, max_size);
        let img_rect = egui::Rect::from_center_size(slot.center(), sz);
        let tint = if muted {
            egui::Color32::from_rgba_unmultiplied(170, 170, 170, 150)
        } else {
            egui::Color32::WHITE
        };
        painter.image(tex, img_rect, full_uv, tint);
    } else {
        let fallback = match team {
            Team::Allies => "[ ALLIES ]",
            Team::Axis => "[ AXIS ]",
            Team::Spectator => "[ OBSERVER ]",
        };
        let font_size = if max_size.x < 48.0 { 9.5 } else { 13.0 };
        painter.text(
            slot.center(),
            egui::Align2::CENTER_CENTER,
            fallback,
            egui::FontId::monospace(font_size),
            if muted {
                egui_colors::TEXT_MUTED
            } else {
                accent
            },
        );
    }
}

pub(super) fn paint_class_icon_in_slot(
    painter: &egui::Painter,
    slot: egui::Rect,
    icons: &LimboIcons,
    class: PlayerClass,
    size: f32,
    muted: bool,
) {
    let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some((tex, _)) = icons.class_icon(class) {
        let img_rect = egui::Rect::from_center_size(slot.center(), egui::vec2(size, size));
        let tint = if muted {
            egui::Color32::from_rgba_unmultiplied(170, 170, 170, 150)
        } else {
            egui::Color32::WHITE
        };
        painter.image(tex, img_rect, full_uv, tint);
    } else {
        painter.text(
            slot.center(),
            egui::Align2::CENTER_CENTER,
            class_fallback_badge(class),
            egui::FontId::monospace(13.0),
            if muted {
                egui_colors::TEXT_MUTED
            } else {
                egui_colors::ACCENT_GOLD
            },
        );
    }
}

pub(super) fn paint_weapon_graphic_in_slot(
    painter: &egui::Painter,
    slot: egui::Rect,
    icons: &LimboIcons,
    weapon_name: &str,
    max_size: egui::Vec2,
    muted: bool,
) {
    let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some((tex, nat)) = icons.weapon_icon(weapon_name) {
        let sz = fit_image_size(nat, max_size);
        let img_rect = egui::Rect::from_center_size(slot.center(), sz);
        let tint = if muted {
            egui::Color32::from_rgba_unmultiplied(180, 180, 180, 150)
        } else {
            egui::Color32::WHITE
        };
        painter.image(tex, img_rect, full_uv, tint);
    } else {
        let tag_size = egui::vec2(slot.width().min(54.0), slot.height().min(20.0));
        let tag_rect = egui::Rect::from_center_size(slot.center(), tag_size);
        painter.rect_filled(tag_rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
        painter.rect_stroke(
            tag_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.text(
            tag_rect.center(),
            egui::Align2::CENTER_CENTER,
            weapon_fallback_tag(weapon_name),
            egui::FontId::monospace(10.0),
            if muted {
                egui_colors::TEXT_MUTED
            } else {
                egui_colors::ACCENT_GOLD
            },
        );
    }
}

pub(super) fn render_notice_banner(ui: &mut egui::Ui, accent: egui::Color32, message: &str) {
    et_box_frame(
        egui_colors::BG_ELEVATED,
        accent,
        egui::Margin::symmetric(8, 6),
    )
    .show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(
            egui::Label::new(
                egui::RichText::new(message)
                    .size(11.5)
                    .strong()
                    .color(accent),
            )
            .wrap_mode(egui::TextWrapMode::Wrap),
        );
    });
}

#[must_use]
pub(super) fn weapon_fallback_tag(weapon_name: &str) -> String {
    let initials: String = weapon_name
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(4)
        .collect();
    if initials.is_empty() {
        "WPN".to_owned()
    } else {
        initials.to_ascii_uppercase()
    }
}

#[must_use]
pub(super) fn player_count_label(count: usize) -> String {
    tr_n("%s player", "%s players", count)
}

#[must_use]
pub(super) fn spectator_count_label(count: usize) -> String {
    tr_n("%s spectator", "%s spectators", count)
}

#[must_use]
pub(super) const fn skill_label(skill: SkillCategory) -> &'static str {
    match skill {
        SkillCategory::BattleSense => tr_noop("Battle Sense"),
        SkillCategory::ExplosivesAndConstruction => tr_noop("Engineering"),
        SkillCategory::FirstAid => tr_noop("First Aid"),
        SkillCategory::Signals => tr_noop("Signals"),
        SkillCategory::LightWeapons => tr_noop("Light Weapons"),
        SkillCategory::HeavyWeapons => tr_noop("Heavy Weapons"),
        SkillCategory::MilitaryIntelligence => tr_noop("Covert Ops"),
    }
}
