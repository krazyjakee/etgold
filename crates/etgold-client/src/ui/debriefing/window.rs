//! Debriefing window shell: title bar, page navigation, shared icons and labels.

use super::*;

pub(super) fn team_label(team: CgTeam) -> (&'static str, egui::Color32) {
    (
        team.display_name(),
        crate::ui::command_map::team_color(team),
    )
}

/// Formats an `impt` play duration in milliseconds (`client->sess.time_played`) as `MM:SS`.
pub(super) fn fmt_time(ms: i32) -> String {
    let secs = ms.max(0) / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Human-readable W:ET gametype label for the debriefing banner (`cg_debriefing.c`).
#[must_use]
pub fn gametype_label(gametype: i32) -> &'static str {
    match gametype {
        2 => tr_noop("OBJECTIVE"),
        3 => tr_noop("STOPWATCH"),
        GT_WOLF_CAMPAIGN => tr_noop("CAMPAIGN"),
        GT_WOLF_LMS => tr_noop("LAST MAN STANDING"),
        GT_WOLF_MAPVOTE => tr_noop("MAP VOTING"),
        GT_WOLF_TERRITORY => tr_noop("TERRITORY"),
        GT_WOLF_FRONTLINE => tr_noop("FRONTLINE"),
        GT_WOLF_CONQUEST => tr_noop("CONQUEST"),
        _ => tr_noop("MATCH"),
    }
}

/// Inferred territory match win condition for post-match debriefing display (#166).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerritoryWinReason {
    /// Opposing HQ region was captured (Territory / Frontline).
    EnemyHqCaptured,
    /// Dominance threshold held for the full hold duration.
    DominanceHold,
    /// Opposing team exhausted all Conquest tickets.
    TicketsExhausted,
    /// Match time limit elapsed; resolved by score / sectors / tickets or draw.
    TimeLimit,
}

impl TerritoryWinReason {
    /// Uppercase military-dossier reason label for the debriefing banner and mission summary.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EnemyHqCaptured => tr_noop("ENEMY HQ CAPTURED"),
            Self::DominanceHold => tr_noop("DOMINANCE HOLD"),
            Self::TicketsExhausted => tr_noop("TICKETS EXHAUSTED"),
            Self::TimeLimit => tr_noop("TIME LIMIT"),
        }
    }
}

/// Post-match Territory / Frontline / Conquest outcome summary for debriefing screens (#166).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryDebriefSummary {
    /// Active territory preset.
    pub mode: TerritoryPreset,
    /// Uppercase mode label (`"TERRITORY"`, `"FRONTLINE"`, `"CONQUEST"`).
    pub mode_label: &'static str,
    /// Winning team (`None` for draw).
    pub winner: Option<CgTeam>,
    /// Inferred win reason.
    pub reason: TerritoryWinReason,
    /// Formatted outcome headline (e.g. `"AXIS VICTORY — ENEMY HQ CAPTURED"`).
    pub headline: String,
    /// Non-HQ sectors controlled by Axis at match end.
    pub axis_sectors: usize,
    /// Non-HQ sectors controlled by Allies at match end.
    pub allies_sectors: usize,
    /// Total non-HQ sectors (or all regions if every region is an HQ).
    pub total_sectors: usize,
    /// Remaining Axis Conquest tickets (`0` outside Conquest).
    pub axis_tickets: u32,
    /// Remaining Allies Conquest tickets (`0` outside Conquest).
    pub allies_tickets: u32,
    /// Final Axis territory score.
    pub axis_score: u32,
    /// Final Allies territory score.
    pub allies_score: u32,
}

/// Infers the triggering [`TerritoryWinReason`] from the decoded end-of-match territory state
/// and winning team (#166).
#[must_use]
pub fn infer_territory_win_reason(
    overlay: TerritoryMapOverlayRef<'_>,
    winner: Option<CgTeam>,
) -> TerritoryWinReason {
    match winner {
        Some(win_team @ (CgTeam::Axis | CgTeam::Allies)) => {
            let loser = if win_team == CgTeam::Axis {
                CgTeam::Allies
            } else {
                CgTeam::Axis
            };
            if overlay
                .regions
                .iter()
                .any(|r| r.is_hq_team == Some(loser) && r.owner == win_team)
            {
                TerritoryWinReason::EnemyHqCaptured
            } else if overlay.hold_team == Some(win_team) && overlay.hold_progress_pct >= 100 {
                TerritoryWinReason::DominanceHold
            } else if overlay.mode == TerritoryPreset::Conquest
                && ((loser == CgTeam::Axis && overlay.axis_tickets == 0)
                    || (loser == CgTeam::Allies && overlay.allies_tickets == 0))
            {
                TerritoryWinReason::TicketsExhausted
            } else {
                TerritoryWinReason::TimeLimit
            }
        }
        _ => {
            if overlay.mode == TerritoryPreset::Conquest
                && overlay.axis_tickets == 0
                && overlay.allies_tickets == 0
            {
                TerritoryWinReason::TicketsExhausted
            } else {
                TerritoryWinReason::TimeLimit
            }
        }
    }
}

/// Builds the complete post-match [`TerritoryDebriefSummary`] from decoded territory state and
/// `winner_override` (falling back to `overlay.winner`) (#166).
#[must_use]
pub fn territory_debrief_summary(
    overlay: TerritoryMapOverlayRef<'_>,
    winner_override: Option<CgTeam>,
) -> TerritoryDebriefSummary {
    let winner = winner_override
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .or(overlay.winner);
    let reason = infer_territory_win_reason(overlay, winner);
    let mode_label = match overlay.mode {
        TerritoryPreset::Territory => "TERRITORY",
        TerritoryPreset::Frontline => "FRONTLINE",
        TerritoryPreset::Conquest => "CONQUEST",
    };
    let headline = match winner {
        Some(CgTeam::Axis) => format!("AXIS VICTORY — {}", reason.label()),
        Some(CgTeam::Allies) => format!("ALLIES VICTORY — {}", reason.label()),
        _ => format!("DRAW — {}", reason.label()),
    };

    let has_non_hq = overlay
        .regions
        .iter()
        .any(|r| r.is_hq_team.is_none() && !r.inactive);
    let mut axis_sectors = 0usize;
    let mut allies_sectors = 0usize;
    let mut total_sectors = 0usize;
    for r in overlay.regions {
        // Inactive regions (small-population layout) are out of play this round.
        if r.inactive || (has_non_hq && r.is_hq_team.is_some()) {
            continue;
        }
        total_sectors += 1;
        match r.owner {
            CgTeam::Axis => axis_sectors += 1,
            CgTeam::Allies => allies_sectors += 1,
            CgTeam::Free | CgTeam::Spectator => {}
        }
    }

    TerritoryDebriefSummary {
        mode: overlay.mode,
        mode_label,
        winner,
        reason,
        headline,
        axis_sectors,
        allies_sectors,
        total_sectors,
        axis_tickets: overlay.axis_tickets,
        allies_tickets: overlay.allies_tickets,
        axis_score: overlay.axis_score,
        allies_score: overlay.allies_score,
    }
}

/// Local player's personal round outcome badge (`VICTORY` / `DEFEAT`) when playing on Axis/Allies.
#[must_use]
pub fn local_round_outcome(
    winner: Option<CgTeam>,
    local_team: Option<CgTeam>,
) -> Option<(&'static str, egui::Color32)> {
    let winner = winner.filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))?;
    let local = local_team.filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))?;
    if winner == local {
        Some((tr_noop("VICTORY"), egui_colors::ACCENT_COMPATIBLE))
    } else {
        Some((tr_noop("DEFEAT"), egui_colors::ACCENT_CRIMSON))
    }
}

/// Stock W:ET VFS textures registered with egui for the debriefing screen.
#[derive(Debug, Clone, Copy, Default)]
pub struct DebriefIcons {
    axis_win_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_win_flag: Option<(egui::TextureId, egui::Vec2)>,
    axis_flag: Option<(egui::TextureId, egui::Vec2)>,
    allies_flag: Option<(egui::TextureId, egui::Vec2)>,
    text_axis: Option<(egui::TextureId, egui::Vec2)>,
    text_allies: Option<(egui::TextureId, egui::Vec2)>,
    pub(super) text_win: Option<(egui::TextureId, egui::Vec2)>,
    classes: [Option<(egui::TextureId, egui::Vec2)>; 5],
    ranks: [Option<(egui::TextureId, egui::Vec2)>; 10],
    medals: [Option<(egui::TextureId, egui::Vec2)>; SK_NUM_SKILLS],
}

impl DebriefIcons {
    pub(super) fn register(contexts: &mut EguiContexts, ui_images: &UiVfsImages) -> Self {
        let mut out = Self::default();
        if ui_images.is_empty() {
            return out;
        }
        out.axis_win_flag =
            team_win_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_win_flag =
            team_win_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.axis_flag =
            team_flag_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.allies_flag =
            team_flag_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_axis =
            team_win_text_path(Team::Axis).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_allies =
            team_win_text_path(Team::Allies).and_then(|p| egui_texture(contexts, ui_images, p));
        out.text_win = egui_texture(contexts, ui_images, "ui/assets/portraits/text_win");
        for (slot, class) in out.classes.iter_mut().zip(PlayerClass::ALL) {
            *slot = egui_texture(contexts, ui_images, class_icon_path(class));
        }
        for (idx, slot) in out.ranks.iter_mut().enumerate() {
            let rank = (idx + 1) as u8;
            *slot = rank_icon_path(rank).and_then(|p| egui_texture(contexts, ui_images, &p));
        }
        for (idx, slot) in out.medals.iter_mut().enumerate() {
            *slot = skill_medal_path(idx).and_then(|p| egui_texture(contexts, ui_images, p));
        }
        out
    }

    pub(super) fn win_flag(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.axis_win_flag.or(self.axis_flag),
            CgTeam::Allies => self.allies_win_flag.or(self.allies_flag),
            _ => None,
        }
    }

    pub(super) fn flag(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.axis_flag,
            CgTeam::Allies => self.allies_flag,
            _ => None,
        }
    }

    pub(super) fn win_text(&self, team: CgTeam) -> Option<(egui::TextureId, egui::Vec2)> {
        match team {
            CgTeam::Axis => self.text_axis,
            CgTeam::Allies => self.text_allies,
            _ => None,
        }
    }

    pub(super) fn class(&self, class: PlayerClass) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = PlayerClass::ALL.iter().position(|c| *c == class)?;
        self.classes[idx]
    }

    pub(super) fn rank(&self, rank: u8) -> Option<(egui::TextureId, egui::Vec2)> {
        let idx = usize::from(rank.checked_sub(1)?);
        self.ranks.get(idx).copied().flatten()
    }

    pub(super) fn medal(&self, skill: usize) -> Option<(egui::TextureId, egui::Vec2)> {
        self.medals.get(skill).copied().flatten()
    }
}

pub(super) fn draw_icon(
    ui: &mut egui::Ui,
    (id, natural): (egui::TextureId, egui::Vec2),
    max_box: egui::Vec2,
) -> egui::Response {
    let size = if natural.x > 0.0 && natural.y > 0.0 {
        let scale = (max_box.x / natural.x).min(max_box.y / natural.y);
        egui::vec2((natural.x * scale).max(1.0), (natural.y * scale).max(1.0))
    } else {
        max_box
    };
    ui.add(egui::Image::new(egui::load::SizedTexture::new(id, size)))
}

/// Cached egui texture for the currently previewed debriefing / map-vote levelshot.
#[derive(Debug, Default)]
pub struct DebriefLevelshotCache {
    map: Option<String>,
    texture: Option<(egui::TextureId, egui::Vec2)>,
}

/// Draws the original W:ET / ET:Legacy intermission debriefing screen (`cg_debriefing.c`):
/// top victory titlebar, 4 switchable main panels (`SCOREBOARD`, `AWARDS`, `STATS`, `MAP VOTE`),
/// and the fixed bottom `CHAT` + `PANELS` navigation row.
#[allow(clippy::too_many_arguments)]
pub fn render_debriefing_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    mut ui_images: Option<ResMut<UiVfsImages>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut db: ResMut<DebriefingState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut chat_writer: MessageWriter<ChatSubmitEvent>,
    mut cached_icons: Local<Option<DebriefIcons>>,
    mut levelshot_cache: Local<DebriefLevelshotCache>,
) {
    let ui_images_changed = ui_images.as_ref().is_some_and(|u| u.is_changed());
    if ui_images_changed {
        *cached_icons = None;
        levelshot_cache.map = None;
        levelshot_cache.texture = None;
    }
    if *screen.get() != UiScreen::InGame || !db.intermission {
        return;
    }
    if !db.show {
        if let Ok(ctx) = contexts.ctx_mut() {
            render_reopen_hint(ctx, &session.cgame.state);
        }
        return;
    }
    let state = &session.cgame.state;
    let show_map_vote =
        state.match_info.gametype == GT_WOLF_MAPVOTE || !db.map_vote.maps.is_empty();
    if db.active_panel == DebriefPanel::MapVote && !show_map_vote {
        db.active_panel = DebriefPanel::Scoreboard;
    }
    if db.map_vote.selected_map.is_none() && !db.map_vote.maps.is_empty() {
        db.map_vote.selected_map = Some(0);
    }

    // Register stock icons and lazily load the preview levelshot before borrowing `ctx_mut()`.
    let icons = *cached_icons.get_or_insert_with(|| {
        ui_images
            .as_deref()
            .map(|imgs| DebriefIcons::register(&mut contexts, imgs))
            .unwrap_or_default()
    });
    let preview_map = match db.active_panel {
        DebriefPanel::MapVote => db
            .map_vote
            .selected_map
            .and_then(|i| db.map_vote.maps.get(i))
            .or_else(|| db.map_vote.maps.first())
            .map(|m| m.bsp.clone()),
        DebriefPanel::Awards if db.campaign.is_none() => {
            let m = state.match_info.map_name.trim();
            (!m.is_empty()).then(|| m.to_owned())
        }
        _ => None,
    };
    if levelshot_cache.map != preview_map {
        levelshot_cache.map = preview_map.clone();
        levelshot_cache.texture = preview_map.as_deref().and_then(|map_name| {
            let vfs = session.vfs.as_deref()?;
            let imgs = images.as_deref_mut()?;
            let ui_imgs = ui_images.as_deref_mut()?;
            let key = ensure_levelshot_loaded(vfs, map_name, imgs, ui_imgs)?;
            egui_texture(&mut contexts, ui_imgs, &key)
        });
    }
    let preview_levelshot = levelshot_cache.texture;

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let snap_flags = session
        .cgame
        .interpolator
        .snap()
        .map_or(0, |s| s.player_state.e_flags);
    let voted = (snap_flags & EF_VOTED != 0) || db.map_vote.sent.is_some();
    let ready = (snap_flags & EF_READY != 0) || db.ready_sent;
    let pulse_secs = time.elapsed_secs();

    let mut chat_out: Vec<ChatSubmitEvent> = Vec::new();
    let mut sends: Vec<String> = Vec::new();
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let db = &mut *db;

    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 48.0).clamp(720.0, 1020.0);
    let win_h = (viewport.y - 48.0).clamp(480.0, 660.0);

    // Translucent outer shell over the intermission camera (individual W:ET panels draw their own
    // dark bordered frames just like `cg_debriefing.c`).
    let outer_frame = egui::Frame::new()
        .fill(egui::Color32::from_rgba_premultiplied(0, 0, 0, 72))
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6));

    egui::Window::new(tr("DEBRIEFING"))
        .id(egui::Id::new("etgold_debriefing"))
        .title_bar(false)
        .frame(outer_frame)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size([win_w, win_h])
        .show(ctx, |ui| {
            let inner_w = (win_w - 12.0).max(700.0);
            const TITLE_H: f32 = 28.0;
            const GAP: f32 = 6.0;
            const BOTTOM_H: f32 = 152.0;
            let main_h = (win_h - 12.0 - TITLE_H - BOTTOM_H - GAP * 2.0).max(260.0);

            // 1. Top banner (`debriefTitleWindow`: x=10, y=4, w=620, h=22).
            render_title_bar(
                ui,
                state,
                db,
                inner_w,
                TITLE_H,
                show_map_vote,
                voted,
                &mut close,
            );
            ui.add_space(GAP);

            // 2. Active main panel (`y=30..356`, ~68% height).
            match db.active_panel {
                DebriefPanel::Scoreboard => {
                    render_scoreboard_panel(ui, state, db, &icons, inner_w, main_h, &mut sends);
                }
                DebriefPanel::Awards => {
                    render_awards_panel(ui, state, db, &icons, preview_levelshot, inner_w, main_h);
                }
                DebriefPanel::Stats => {
                    render_stats_panel(ui, state, db, &icons, inner_w, main_h, &mut sends);
                }
                DebriefPanel::MapVote => {
                    render_map_vote_panel(
                        ui,
                        db,
                        voted,
                        preview_levelshot,
                        inner_w,
                        main_h,
                        &mut sends,
                    );
                }
            }
            ui.add_space(GAP);

            // 3. Bottom row (`CHAT` ~79% width + `PANELS` ~21% width, exact `cg_debriefing.c`).
            const BOTTOM_GAP: f32 = 6.0;
            let panels_w = (inner_w * 0.205).clamp(146.0, 210.0).floor();
            let chat_w = (inner_w - BOTTOM_GAP - panels_w).max(400.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = BOTTOM_GAP;
                db_panel_window(
                    ui,
                    &tr("CHAT"),
                    egui::vec2(chat_w, BOTTOM_H),
                    |ui, body_h| {
                        chat_panel(ui, state, db, ready, body_h, &mut chat_out, &mut sends);
                    },
                );
                db_panel_window(
                    ui,
                    &tr("PANELS"),
                    egui::vec2(panels_w, BOTTOM_H),
                    |ui, body_h| {
                        render_panels_nav(ui, db, show_map_vote, voted, pulse_secs, body_h);
                    },
                );
            });
        });
    if close {
        db.show = false;
    }
    for s in sends {
        forward.write(ForwardToServerCommand(s));
    }
    for event in chat_out {
        chat_writer.write(event);
    }
}

/// Top mission outcome bar (`debriefTitleWindow`, `CG_Debriefing_MissionTitle_Draw`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_title_bar(
    ui: &mut egui::Ui,
    state: &CGameState,
    db: &mut DebriefingState,
    width: f32,
    height: f32,
    show_map_vote: bool,
    voted: bool,
    close: &mut bool,
) {
    let territory_summary = state.territory.is_active().then(|| {
        territory_debrief_summary(state.territory.map_overlay_ref(), state.match_info.winner)
    });
    let winner = territory_summary
        .as_ref()
        .map_or(state.match_info.winner, |t| t.winner);
    let accent = winner
        .filter(|t| matches!(t, CgTeam::Axis | CgTeam::Allies))
        .map_or(egui_colors::ACCENT_GOLD, |t| team_label(t).1);
    let local_team = state.local_player().map(|p| p.team);
    let headline = if let Some(ref t) = territory_summary {
        t.headline.clone()
    } else {
        match winner {
            Some(CgTeam::Axis) => tr_fmt("%s WIN!", &[&tr("AXIS")]),
            Some(CgTeam::Allies) => tr_fmt("%s WIN!", &[&tr("ALLIES")]),
            _ => tr("IT'S A TIE!"),
        }
    };
    let mode_text = tr(territory_summary.as_ref().map_or_else(
        || gametype_label(state.match_info.gametype),
        |t| t.mode_label,
    ));
    let map_upper = state.match_info.map_name.trim().to_ascii_uppercase();
    let meta = if map_upper.is_empty() {
        mode_text
    } else {
        format!("{map_upper}  •  {mode_text}")
    };

    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            ui.set_max_size(egui::vec2(width, height));
            et_box_frame(
                egui_colors::ET_HEADER_OLIVE,
                egui_colors::ET_BORDER,
                egui::Margin::symmetric(8, 3),
            )
            .show(ui, |ui| {
                ui.set_width((width - 18.0).max(200.0));
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&headline)
                            .strong()
                            .size(14.0)
                            .color(accent),
                    );
                    if let Some((badge, badge_color)) = local_round_outcome(winner, local_team) {
                        et_box_frame(
                            egui_colors::BG_DARK,
                            badge_color,
                            egui::Margin::symmetric(5, 1),
                        )
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(tr(badge))
                                    .strong()
                                    .size(10.0)
                                    .color(badge_color),
                            );
                        });
                    }
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(meta)
                            .size(11.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if et_close_x_button(ui).clicked() {
                            *close = true;
                        }
                        if show_map_vote && !voted && db.active_panel != DebriefPanel::MapVote {
                            ui.add_space(6.0);
                            let btn = egui::Button::new(
                                egui::RichText::new(tr("VOTE NOW"))
                                    .size(10.5)
                                    .strong()
                                    .color(egui::Color32::from_rgb(255, 232, 64)),
                            )
                            .fill(egui::Color32::from_rgba_premultiplied(150, 32, 24, 210))
                            .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
                            .corner_radius(egui::CornerRadius::ZERO)
                            .min_size(egui::vec2(78.0, 18.0));
                            if ui.add(btn).clicked() {
                                db.active_panel = DebriefPanel::MapVote;
                            }
                        }
                    });
                });
            });
        },
    );
}

/// Bottom-right `PANELS` navigation stack (`buttonPanelWindow`: `SCOREBOARD`, `AWARDS`, `STATS`,
/// pulsing `VOTE NOW` / `MAP VOTE`, and `NEXT`).
pub(super) fn render_panels_nav(
    ui: &mut egui::Ui,
    db: &mut DebriefingState,
    show_map_vote: bool,
    voted: bool,
    pulse_secs: f32,
    body_h: f32,
) {
    let btn_w = ui.available_width().max(110.0);
    const GAP: f32 = 3.0;
    let btn_h = ((body_h - GAP * 4.0) / 5.0).clamp(18.0, 23.0);
    ui.spacing_mut().item_spacing.y = GAP;

    if et_tab_button(
        ui,
        &tr("SCOREBOARD"),
        db.active_panel == DebriefPanel::Scoreboard,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Scoreboard;
    }
    if et_tab_button(
        ui,
        &tr("AWARDS"),
        db.active_panel == DebriefPanel::Awards,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Awards;
    }
    if et_tab_button(
        ui,
        &tr("STATS"),
        db.active_panel == DebriefPanel::Stats,
        egui::vec2(btn_w, btn_h),
    )
    .clicked()
    {
        db.active_panel = DebriefPanel::Stats;
    }
    if show_map_vote {
        if !voted && db.active_panel != DebriefPanel::MapVote {
            // `CG_Debriefing_VoteButton_Draw`: flashing red/yellow highlight until voted.
            let pulse = (pulse_secs * 3.5).sin().abs();
            let fill = egui::Color32::from_rgba_unmultiplied(
                (110.0 + 135.0 * pulse) as u8,
                (38.0 + 28.0 * pulse) as u8,
                22,
                215,
            );
            let btn = egui::Button::new(
                egui::RichText::new(tr("VOTE NOW"))
                    .size(11.5)
                    .strong()
                    .color(egui::Color32::from_rgb(255, 235, 60)),
            )
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
            .corner_radius(egui::CornerRadius::ZERO)
            .min_size(egui::vec2(btn_w, btn_h));
            if ui.add(btn).clicked() {
                db.active_panel = DebriefPanel::MapVote;
            }
        } else {
            let label = if voted {
                tr("MAP VOTE")
            } else {
                tr("VOTE NOW")
            };
            if et_tab_button(
                ui,
                &label,
                db.active_panel == DebriefPanel::MapVote,
                egui::vec2(btn_w, btn_h),
            )
            .clicked()
            {
                db.active_panel = DebriefPanel::MapVote;
            }
        }
    } else {
        ui.allocate_exact_size(egui::vec2(btn_w, btn_h), egui::Sense::hover());
    }
    if et_button(ui, &tr("NEXT"), egui::vec2(btn_w, btn_h)).clicked() {
        db.active_panel = db.active_panel.next(show_map_vote);
    }
}
