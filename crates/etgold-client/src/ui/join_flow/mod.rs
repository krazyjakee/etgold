//! Guided 4-step match join flow (Team -> Class -> Weapon -> Deploy).
//!
//! Opens automatically once on a fresh live server connection when the match is ready and the
//! local player is unassigned/spectating, so new players can choose a team, class, and loadout
//! without knowing the Limbo keybind (`L`).

mod state;
mod steps;
#[cfg(test)]
mod tests;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::CGameState;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::ui_team;
use crate::ui::debriefing::DebriefingState;
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::limbo::{LimboAvailability, LimboIcons, LimboIconsKey};
use crate::ui::state::{LimboActionEvent, LimboViewModel, UiOverlays, UiScreen};
use crate::ui::theme::{egui_colors, et_button, et_ingame_frame, et_titlebar};
use crate::ui::vfs_assets::UiVfsImages;

pub use state::{
    DeployStatus, JoinFlowSnapshot, JoinFlowState, JoinStep, LiveConnectionId, TeamChoiceStatus,
    TeamJoinAvailability, classify_deploy_rejection, deploy_blocker_reason, live_connection_id,
    refresh_loadout_for_selection, sync_join_flow_lifecycle_system,
};

use state::live_server_toggles_and_balance;
use steps::{
    render_step_class, render_step_deploy, render_step_progress_bar, render_step_team,
    render_step_weapon,
};

/// Seconds to wait for the server to confirm a `team` deploy command before surfacing a
/// recoverable rejection/retry state.
pub const DEPLOY_SUBMIT_TIMEOUT_SECS: f64 = 3.0;
/// Fallback message shown when a deploy submission times out without an explicit server reason.
const DEFAULT_DEPLOY_REJECT_REASON: &str =
    "Server did not accept this deployment. Revise your choice and try again.";
/// Minimum outer width of the guided Join Match modal (divides cleanly into 2, 3, and 4 columns).
const JOIN_FLOW_MIN_WIDTH: f32 = 522.0;
/// Maximum outer width of the guided Join Match modal (divides cleanly into 2, 3, and 4 columns).
const JOIN_FLOW_MAX_WIDTH: f32 = 738.0;
/// Horizontal padding consumed by `et_ingame_frame()` (`Margin::same(6)` -> 6px left + 6px right).
const JOIN_FLOW_WINDOW_INSET: f32 = 12.0;
/// Fixed column count for primary and secondary weapon cards so every class shares one grid.
const WEAPON_GRID_COLS: usize = 3;
/// Uniform gap between cards in the team and weapon grids.
const CARD_GRID_GAP: f32 = 8.0;
/// Uniform height of Step 1 team cards.
const TEAM_CARD_HEIGHT: f32 = 158.0;
/// Uniform height of Step 2 class rows.
const CLASS_ROW_HEIGHT: f32 = 48.0;
/// Uniform height of Step 3 primary weapon cards across all classes.
const PRIMARY_CARD_HEIGHT: f32 = 88.0;
/// Uniform height of Step 3 secondary weapon cards across all classes.
const SECONDARY_CARD_HEIGHT: f32 = 52.0;
/// Uniform height of top step progress chips.
const STEP_CHIP_HEIGHT: f32 = 24.0;
/// Uniform height of footer navigation buttons across all steps.
const FOOTER_BUTTON_HEIGHT: f32 = 28.0;

/// Computes a uniform integer-pixel card width for `cols` equal columns with `gap` spacing inside
/// `available_width`, guaranteed never to overflow `available_width`.
#[must_use]
fn fixed_grid_card_width(available_width: f32, cols: usize, gap: f32) -> f32 {
    let cols_f = cols.max(1) as f32;
    let total_gap = gap * (cols.saturating_sub(1) as f32);
    ((available_width - total_gap) / cols_f).floor().max(1.0)
}

/// Per-frame egui texture cache for the guided join flow.
#[derive(Default)]
pub struct JoinFlowCache {
    icons: LimboIcons,
    icons_key: Option<LimboIconsKey>,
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
        cache.icons_key = Some(LimboIconsKey {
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
    let now_secs = time.elapsed_secs_f64();

    let icons = &cache.icons;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x * 0.72)
        .clamp(JOIN_FLOW_MIN_WIDTH, JOIN_FLOW_MAX_WIDTH)
        .floor();
    let content_w = win_w - JOIN_FLOW_WINDOW_INSET;
    let mut open_classic_limbo = false;
    let mut emit_confirm = false;

    egui::Window::new("JOIN MATCH")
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
            et_titlebar(ui, "JOIN MATCH", |ui| {
                if et_button(ui, "LIMBO & MAP", egui::vec2(104.0, 18.0)).clicked() {
                    open_classic_limbo = true;
                }
                ui.label(egui::RichText::new("|").color(egui_colors::ET_BORDER));
                ui.label(
                    egui::RichText::new(format!("OPERATION: {map_name}"))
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
