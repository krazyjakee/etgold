//! Spectator and death-state HUD (ET:Legacy `cg_draw.c` `CG_DrawFollow`, `CG_DrawSpectator`,
//! `CG_DrawSpectatorMessage`, `CG_DrawLimboMessage`) plus spectator nameplates
//! (`cg_drawSpectatorNames`) and the `cg_specHelp` / `spechelp` key help, with the multiview
//! (`CG_ViewingDraw`, `mvactivate` help) and shoutcaster (`cg_shoutcastDrawHealth`) variants.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::shoutcast::{health_fraction, player_health, player_max_health};
use etgold_cgame::{CGameRenderEvent, GT_WOLF_LMS, Team as CgTeam};
use etgold_cvar::{CvarFlags, CvarRegistry, strip_colors};
use etgold_physics::{PERS_TEAM, PmFlags, STAT_HEALTH, TEAM_SPECTATOR};

use crate::audio::announcer::reinforce_seconds;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::ET_PLAYER;
use crate::cmd::{CmdSystems, LocalCommandEvent};
use crate::demo_play::DemoPlayback;
use crate::input::{InputKey, KeyBindTable};
use crate::render::SkyPortalCamera;
use crate::render::multiview::{MultiviewCamera, MultiviewViews};
use crate::ui::CvarStore;
use crate::ui::join_flow::JoinFlowState;
use crate::ui::theme::{egui_colors, et_ingame_frame, et_primary_button, quake_colored_layout_job};

/// `persEnum_t::PERS_RESPAWNS_LEFT` (`-1` = unlimited).
pub const PERS_RESPAWNS_LEFT: usize = 7;
/// `persEnum_t::PERS_RESPAWNS_PENALTY`.
pub const PERS_RESPAWNS_PENALTY: usize = 8;
/// Nameplate height above the player origin (`CG_PlayerFloatText`, head + 8).
const NAMEPLATE_HEIGHT: f32 = 64.0;

/// `(name, ET:Legacy default)` spectator HUD cvars (`CVAR_ARCHIVE`).
pub const SPECTATOR_CVARS: &[(&str, &str)] =
    &[("cg_specHelp", "1"), ("cg_drawSpectatorNames", "2")];

/// Inputs for the spectator / death-state text, decoded from `cg.snap->ps` and `cgs`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpectatorView {
    /// `cg.clientNum`.
    pub local_client_num: i32,
    /// `cg.snap->ps.clientNum` (the followed player while following).
    pub ps_client_num: i32,
    /// `ps.pm_flags`.
    pub pm_flags: i32,
    /// `ps.stats[STAT_HEALTH]`.
    pub health: i32,
    /// `ps.persistant[PERS_TEAM]`.
    pub ps_team: i32,
    /// `cgs.clientinfo[cg.clientNum].team`.
    pub local_team: CgTeam,
    /// Name of `ps.clientNum` (color codes kept).
    pub followed_name: String,
    /// `ps.persistant[PERS_RESPAWNS_LEFT]`.
    pub respawns_left: i32,
    /// `ps.persistant[PERS_RESPAWNS_PENALTY]`.
    pub respawns_penalty: i32,
    /// `cgs.gametype == GT_WOLF_LMS`.
    pub lms: bool,
    /// `CG_CalculateReinfTime` for the local player's team.
    pub local_reinf_secs: i32,
    /// `CG_CalculateReinfTime` for the followed player's team.
    pub followed_reinf_secs: i32,
    /// Followed team's deployment interval in seconds (`cg_red/bluelimbotime / 1000`).
    pub followed_deploy_secs: i32,
    /// Local client is a shoutcaster (`clientinfo.shoutcaster`).
    pub shoutcaster: bool,
    /// Server allows multiview (`cgs.mvAllowed`).
    pub mv_allowed: bool,
    /// Multiview has merged clients (`cg.mvTotalClients > 0`).
    pub mv_active: bool,
    /// Name of the multiview main-view player (`CG_ViewingDraw`).
    pub mv_viewing: Option<String>,
}

impl SpectatorView {
    fn flag(&self, flag: PmFlags) -> bool {
        PmFlags::from_bits_truncate(self.pm_flags as u32).contains(flag)
    }

    /// `ps.persistant[PERS_TEAM] == TEAM_SPECTATOR`.
    #[must_use]
    pub fn is_spectator(&self) -> bool {
        self.ps_team == TEAM_SPECTATOR
    }

    /// `PMF_FOLLOW`.
    #[must_use]
    pub fn is_following(&self) -> bool {
        self.flag(PmFlags::FOLLOW)
    }

    /// `PMF_LIMBO`.
    #[must_use]
    pub fn in_limbo(&self) -> bool {
        self.flag(PmFlags::LIMBO)
    }
}

/// Key names used in the help lines (`Binding_FromName`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpectatorKeys {
    /// `openlimbomenu`.
    pub limbo: String,
    /// `+attack`.
    pub attack: String,
    /// `weapalt`.
    pub weapalt: String,
    /// `+moveup`.
    pub moveup: String,
    /// `mvactivate`.
    pub mvactivate: String,
}

impl Default for SpectatorKeys {
    fn default() -> Self {
        Self {
            limbo: "ESCAPE".to_owned(),
            attack: "MOUSE1".to_owned(),
            weapalt: "MOUSE2".to_owned(),
            moveup: "SPACE".to_owned(),
            mvactivate: "(mvactivate)".to_owned(),
        }
    }
}

impl SpectatorKeys {
    /// Resolves the bound keys (`(command)` when unbound, `ESCAPE` for an unbound limbo menu).
    #[must_use]
    pub fn from_binds(binds: &KeyBindTable) -> Self {
        let key = |cmd: &str| {
            binds.key_for_command(cmd).map_or_else(
                || format!("({cmd})"),
                |k| k.to_quake_name().to_ascii_uppercase(),
            )
        };
        let limbo = binds.key_for_command("openlimbomenu").map_or_else(
            || "ESCAPE".to_owned(),
            |k| k.to_quake_name().to_ascii_uppercase(),
        );
        Self {
            limbo,
            attack: key("+attack"),
            weapalt: key("weapalt"),
            moveup: key("+moveup"),
            mvactivate: key("mvactivate"),
        }
    }
}

/// Text blocks of the spectator / death-state HUD (Quake color codes kept).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpectatorHudText {
    /// `CG_DrawSpectator`: `SPECTATOR` status line.
    pub status: Option<String>,
    /// `CG_DrawFollow`: deploy countdown and `Following <name>`.
    pub follow: Vec<String>,
    /// `CG_DrawLimboMessage`: reinforcement countdown and the wounded / tap-out prompt.
    pub limbo: Vec<String>,
    /// Compact icon-oriented tap-out hint `(key, label)` while wounded (#322).
    pub limbo_hint: Option<(String, String)>,
    /// `CG_DrawSpectatorMessage`: key help (hidden by `cg_specHelp 0` / `spechelp`).
    pub help: Vec<String>,
    /// Compact icon-oriented key help `(key, label)` rows (#322).
    pub help_hints: Vec<(String, String)>,
}

fn seconds(n: i32) -> &'static str {
    if n == 1 { "second" } else { "seconds" }
}

/// Builds the spectator / follow / limbo / wounded text for one frame.
#[must_use]
pub fn spectator_hud_text(
    view: &SpectatorView,
    keys: &SpectatorKeys,
    show_help: bool,
) -> SpectatorHudText {
    let mut text = SpectatorHudText::default();
    let following_other = view.ps_client_num != view.local_client_num;

    if view.is_spectator() {
        text.status = Some("SPECTATOR".to_owned());
    }

    // CG_DrawSpectatorMessage (not for shoutcasters).
    if show_help && !view.shoutcaster && (view.in_limbo() || view.is_spectator()) {
        text.help = vec![
            format!("Press {} to open Limbo Menu", keys.limbo),
            format!("Press {} to follow next player", keys.attack),
            format!("Press {} to follow previous player", keys.weapalt),
        ];
        text.help_hints = vec![
            (keys.limbo.clone(), "Limbo menu".to_owned()),
            (keys.attack.clone(), "Next player".to_owned()),
            (keys.weapalt.clone(), "Prev player".to_owned()),
        ];
        if view.local_team == CgTeam::Spectator && view.mv_allowed {
            let action = if view.mv_active {
                "disable"
            } else {
                "activate"
            };
            text.help.push(format!(
                "Press {} to {action} multiview mode",
                keys.mvactivate
            ));
            let short = if view.mv_active {
                "Exit multiview"
            } else {
                "Multiview"
            };
            text.help_hints
                .push((keys.mvactivate.clone(), short.to_owned()));
        }
    }

    // CG_ViewingDraw replaces CG_DrawFollow while multiview is active.
    if view.mv_active
        && let Some(name) = &view.mv_viewing
    {
        text.follow.push(format!("Viewing {name}"));
    } else if view.is_following() && !view.shoutcaster {
        if view.in_limbo() {
            if !view.lms {
                let line = if view.respawns_left == 0 {
                    if view.respawns_penalty >= 0 {
                        let n = view.followed_reinf_secs
                            + view.respawns_penalty * view.followed_deploy_secs;
                        format!("Bonus Life! Deploying in ^3{n} ^*{}", seconds(n))
                    } else {
                        "No more deployments this round".to_owned()
                    }
                } else {
                    let n = view.followed_reinf_secs;
                    format!("Deploying in ^3{n} ^*{}", seconds(n))
                };
                text.follow.push(line);
            }
            if following_other {
                text.follow
                    .push(format!("(Following {}^*)", view.followed_name));
            }
        } else {
            text.follow
                .push(format!("Following {}", view.followed_name));
        }
    }

    // CG_DrawLimboMessage: only while wounded (dead but not yet in limbo).
    if view.health <= 0 && !view.in_limbo() && view.local_team != CgTeam::Spectator {
        if view.lms {
            text.limbo.push("Waiting for medic".to_owned());
        } else {
            let status = if view.respawns_left == 0 {
                "Waiting for medic · No reinforcements".to_owned()
            } else {
                let n = view.local_reinf_secs;
                let color = if n > 2 { "^3" } else { "^1" };
                format!("Waiting for medic · Deploying in {color}{n}s")
            };
            text.limbo.push(status);
            let action = if view.respawns_left == 0 {
                "Tap out"
            } else {
                "Reinforce"
            };
            text.limbo_hint = Some((keys.moveup.clone(), action.to_owned()));
        }
    }
    text
}

/// Whether spectator nameplates are drawn: spectating (not following) with
/// `cg_drawSpectatorNames > 0`.
#[must_use]
pub fn draw_spectator_names(view: &SpectatorView, mode: i32) -> bool {
    mode > 0 && view.is_spectator()
}

/// Whether floating player info is drawn (`CG_PlayerSprites`): spectating, or following as a
/// shoutcaster.
#[must_use]
pub fn draw_float_info(view: &SpectatorView) -> bool {
    view.is_spectator() || (view.is_following() && view.shoutcaster)
}

/// Floating text above a player: `cg_drawSpectatorNames` name plus the shoutcaster
/// `cg_shoutcastDrawHealth 1` health (`^1` Axis / `^$` Allies); `sc_health_mode` is `0` for
/// non-shoutcasters.
#[must_use]
pub fn float_text(
    name: &str,
    names_mode: i32,
    sc_health_mode: i32,
    team: CgTeam,
    health: i32,
) -> Option<String> {
    let hp = format!(
        "{}{health}hp",
        if team == CgTeam::Axis { "^1" } else { "^$" }
    );
    if names_mode > 0 {
        let name = nameplate_text(name, names_mode);
        Some(if sc_health_mode == 1 {
            format!("{name} {hp}")
        } else {
            name
        })
    } else if sc_health_mode == 1 {
        Some(hp)
    } else {
        None
    }
}

/// Nameplate text for `cg_drawSpectatorNames` (`1` clean, `2` colored).
#[must_use]
pub fn nameplate_text(name: &str, mode: i32) -> String {
    if mode == 1 {
        strip_colors(name)
    } else {
        name.to_owned()
    }
}

/// `spechelp` toggle (`CG_toggleSpecHelp_f`).
#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct SpectatorHudState {
    /// Help hidden by `spechelp` until toggled again.
    pub help_hidden: bool,
}

fn decode_view(
    session: &ClientGameSession,
    cg_time_ms: i32,
    mv: Option<&MultiviewViews>,
) -> Option<SpectatorView> {
    let cgame = &session.cgame;
    let ps = &cgame.interpolator.snap()?.player_state;
    let state = &cgame.state;
    let mi = &state.match_info;
    let pers = |i: usize| ps.persistant.get(i).copied().map_or(0, i32::from);
    let team_of = |num: i32| {
        state
            .players
            .get(&num)
            .map_or(CgTeam::Spectator, |p| p.team)
    };
    let reinf = |team: CgTeam| {
        let (interval, offset) = match team {
            CgTeam::Axis => (mi.axis_reinforce_interval_ms, mi.axis_reinforce_offset_ms),
            CgTeam::Allies => (
                mi.allies_reinforce_interval_ms,
                mi.allies_reinforce_offset_ms,
            ),
            _ => return (0, 0),
        };
        (
            reinforce_seconds(cg_time_ms, mi.level_start_time_ms, interval, offset, 0),
            interval / 1000,
        )
    };
    let followed_team = team_of(ps.client_num);
    let (followed_reinf_secs, followed_deploy_secs) = reinf(followed_team);
    Some(SpectatorView {
        local_client_num: state.local_client_num,
        ps_client_num: ps.client_num,
        pm_flags: ps.pm_flags,
        health: ps.stats.get(STAT_HEALTH).copied().map_or(0, i32::from),
        ps_team: pers(PERS_TEAM),
        local_team: team_of(state.local_client_num),
        followed_name: state
            .players
            .get(&ps.client_num)
            .map(|p| p.name.clone())
            .unwrap_or_default(),
        respawns_left: pers(PERS_RESPAWNS_LEFT),
        respawns_penalty: pers(PERS_RESPAWNS_PENALTY),
        lms: mi.gametype == GT_WOLF_LMS,
        local_reinf_secs: reinf(team_of(state.local_client_num)).0,
        followed_reinf_secs,
        followed_deploy_secs,
        shoutcaster: state.cast.is_shoutcaster(state.local_client_num),
        mv_allowed: state.cast.mv_allowed,
        mv_active: mv.is_some_and(|m| m.state.total_clients() > 0),
        mv_viewing: mv
            .and_then(|m| m.state.main_pid())
            .and_then(|pid| state.players.get(&pid))
            .map(|p| p.name.clone()),
    })
}

fn register_spectator_cvars(reg: &mut CvarRegistry) {
    for &(name, default) in SPECTATOR_CVARS {
        let _ = reg.register(name, default, CvarFlags::ARCHIVE);
    }
}

fn register_spectator_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_spectator_cvars(&mut cvars.0);
    }
}

fn handle_spechelp_command_system(
    mut reader: MessageReader<LocalCommandEvent>,
    mut state: ResMut<SpectatorHudState>,
) {
    for ev in reader.read() {
        if ev.name() == "spechelp" {
            state.help_hidden = !state.help_hidden;
        }
    }
}

fn text_block(ui: &mut egui::Ui, lines: &[String], size: f32) {
    for line in lines {
        ui.add(
            egui::Label::new(quake_colored_layout_job(
                line,
                egui::FontId::proportional(size),
                egui::Color32::WHITE,
            ))
            .extend(),
        );
    }
}

/// Whether the spectator UI should show an obvious Deploy action so a spectating player can
/// enter the match at any time without knowing a keybind (#377).
#[must_use]
pub fn show_spectator_deploy_prompt(
    view: &SpectatorView,
    live_connected: bool,
    demo_active: bool,
) -> bool {
    live_connected && !demo_active && !view.shoutcaster && view.local_team == CgTeam::Spectator
}

/// Optional UI/session resources grouped for [`render_spectator_hud_system`] so it stays compact.
#[derive(bevy::ecs::system::SystemParam)]
struct SpectatorDeployParams<'w> {
    overlays: Option<ResMut<'w, crate::ui::UiOverlays>>,
    ingame_menu: Option<Res<'w, crate::ui::ingame_menu::IngameMenuState>>,
    debriefing: Option<Res<'w, crate::ui::debriefing::DebriefingState>>,
    join_flow: Option<ResMut<'w, JoinFlowState>>,
    demo: Option<Res<'w, DemoPlayback>>,
}

/// `Update`: pressing unbound `Enter` while spectating a live match reopens the guided join
/// flow (`#377`), complementing the visible bottom-center Deploy action bar.
#[allow(clippy::too_many_arguments)]
pub fn spectator_deploy_shortcut_system(
    keys: Option<Res<ButtonInput<KeyCode>>>,
    screen: Option<Res<State<crate::ui::UiScreen>>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    binds: Option<Res<KeyBindTable>>,
    demo: Option<Res<DemoPlayback>>,
    overlays: Option<ResMut<crate::ui::UiOverlays>>,
    join_flow: Option<ResMut<JoinFlowState>>,
    ingame_menu: Option<Res<crate::ui::ingame_menu::IngameMenuState>>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    quick_message: Option<Res<crate::ui::quickmessage::QuickMessageMenu>>,
) {
    let Some(keys) = keys else {
        return;
    };
    if !keys.just_pressed(KeyCode::Enter) {
        return;
    }
    if screen
        .as_deref()
        .is_some_and(|s| *s.get() != crate::ui::UiScreen::InGame)
    {
        return;
    }
    let Some(frame) = frame.filter(|f| f.active) else {
        return;
    };
    let (Some(session), Some(mut overlays), Some(mut join_flow)) = (session, overlays, join_flow)
    else {
        return;
    };
    if overlays.captures_cursor_or_keys()
        || overlays.show_scoreboard
        || ingame_menu.as_deref().is_some_and(|m| m.open)
        || debriefing.as_deref().is_some_and(|d| d.show)
        || quick_message.as_deref().is_some_and(|qm| qm.open.is_some())
    {
        return;
    }
    if binds
        .as_deref()
        .is_some_and(|b| b.get(InputKey::Key(KeyCode::Enter)).is_some())
    {
        return;
    }
    let demo_active = demo.as_deref().is_some_and(DemoPlayback::active);
    let Some(view) = decode_view(&session, frame.cg_time_ms, None) else {
        return;
    };
    if show_spectator_deploy_prompt(&view, session.is_connected(), demo_active) {
        join_flow.reopen_for_deploy();
        overlays.show_join_flow = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_spectator_hud_system(
    mut contexts: EguiContexts,
    screen: Option<Res<State<crate::ui::UiScreen>>>,
    mut deploy: SpectatorDeployParams<'_>,
    hud: Option<Res<crate::ui::HudViewModel>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    binds: Res<KeyBindTable>,
    hud_state: Res<SpectatorHudState>,
    mv: Option<Res<MultiviewViews>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut cached_keys: Local<Option<(u64, SpectatorKeys)>>,
) {
    if binds.is_changed() {
        *cached_keys = None;
    }
    if !frame.active
        || screen
            .as_deref()
            .is_some_and(|s| *s.get() != crate::ui::UiScreen::InGame)
        || deploy.overlays.as_deref().is_some_and(|o| {
            o.show_limbo
                || o.show_scoreboard
                || o.show_join_flow
                || o.show_settings
                || o.show_console
                || o.show_dev_tools
        })
        || deploy.ingame_menu.as_deref().is_some_and(|m| m.open)
        || deploy.debriefing.as_deref().is_some_and(|d| d.show)
    {
        return;
    }
    let Some(view) = decode_view(&session, frame.cg_time_ms, mv.as_deref()) else {
        return;
    };
    let demo_active = deploy.demo.as_deref().is_some_and(DemoPlayback::active);
    let show_deploy = show_spectator_deploy_prompt(&view, session.is_connected(), demo_active);
    // Alive playing client with no spectator/limbo/multiview banner: skip keybind scans and egui.
    if view.health > 0
        && !view.shoutcaster
        && !view.in_limbo()
        && !view.is_spectator()
        && !view.mv_active
        && !view.is_following()
        && !show_deploy
    {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let show_help = cvars.0.get_i32("cg_specHelp").unwrap_or(1) > 0 && !hud_state.help_hidden;
    let keys_gen = binds.generation();
    if cached_keys.as_ref().is_none_or(|(g, _)| *g != keys_gen) {
        *cached_keys = Some((keys_gen, SpectatorKeys::from_binds(&binds)));
    }
    let Some((_, keys)) = cached_keys.as_ref() else {
        return;
    };
    let text = spectator_hud_text(&view, keys, show_help);
    let screen_rect = ctx.content_rect();
    let hud_scale = hud
        .as_deref()
        .map_or_else(
            || cvars.0.get_f32("cg_hudScale").unwrap_or(1.0),
            |h| h.hud_scale,
        )
        .clamp(0.5, 2.0);
    let vs = crate::ui::virtual_screen::VirtualScreen::new(
        screen_rect.width(),
        screen_rect.height(),
        hud_scale,
    );
    let text_scale = (vs.scale / 1.5).clamp(0.75, 2.0);
    let frame_style = egui::Frame::new()
        .fill(egui::Color32::from_black_alpha(150))
        .inner_margin(egui::Margin::same(5));

    // Center-aligned follow / deployment countdown (`CG_DrawFollow`, #318).
    if !text.follow.is_empty() {
        let follow_r = vs.to_screen(
            crate::ui::virtual_screen::VRect::new(160.0, 32.0, 320.0, 28.0),
            crate::ui::virtual_screen::HAnchor::Center,
            crate::ui::virtual_screen::VAnchor::Top,
        );
        egui::Area::new(egui::Id::new("etgold_spectator_follow"))
            .order(egui::Order::Background)
            .interactable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, follow_r.y))
            .show(ctx, |ui| {
                frame_style.show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        text_block(ui, &text.follow, 14.0 * text_scale);
                    });
                });
            });
    }

    // Centered, simplified wounded status + tap-out prompt (`CG_DrawLimboMessage`).
    if !text.limbo.is_empty() {
        let wounded_frame = egui::Frame::new()
            .fill(egui::Color32::from_black_alpha(150))
            .inner_margin(egui::Margin::symmetric(12, 8));
        egui::Area::new(egui::Id::new("etgold_spectator_limbo"))
            .order(egui::Order::Background)
            .interactable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                wounded_frame.show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        text_block(ui, &text.limbo, 13.0 * text_scale);
                        if let Some((key, label)) = &text.limbo_hint {
                            ui.add_space(5.0);
                            crate::ui::input_hints::render_input_hint(
                                ui,
                                key,
                                label,
                                11.5 * text_scale,
                            );
                        }
                    });
                });
            });
    }

    // Compact icon-oriented spectator key hints remain in the left column (#322).
    if !text.help_hints.is_empty() {
        let left_r = vs.to_screen(
            crate::ui::virtual_screen::VRect::new(4.0, 124.0, 278.0, 38.0),
            crate::ui::virtual_screen::HAnchor::Left,
            crate::ui::virtual_screen::VAnchor::Top,
        );
        egui::Area::new(egui::Id::new("etgold_spectator_text"))
            .order(egui::Order::Background)
            .interactable(false)
            .fixed_pos(egui::pos2(
                screen_rect.min.x + left_r.x,
                screen_rect.min.y + left_r.y,
            ))
            .show(ctx, |ui| {
                let hint_size = 12.0 * text_scale;
                frame_style.show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    for (key, label) in &text.help_hints {
                        crate::ui::input_hints::render_input_hint(ui, key, label, hint_size);
                    }
                });
            });
    }
    if show_deploy {
        let enter_unbound = binds.get(InputKey::Key(KeyCode::Enter)).is_none();
        let mut trigger_deploy = false;
        let deploy_r = vs.to_screen(
            crate::ui::virtual_screen::VRect::new(190.0, 384.0, 260.0, 34.0),
            crate::ui::virtual_screen::HAnchor::Center,
            crate::ui::virtual_screen::VAnchor::Bottom,
        );
        egui::Area::new(egui::Id::new("etgold_spectator_deploy_action"))
            .order(egui::Order::Middle)
            .interactable(true)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, deploy_r.y))
            .show(ctx, |ui| {
                et_ingame_frame()
                    .stroke(egui::Stroke::new(1.2, egui_colors::ACCENT_GOLD))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let btn_scale = text_scale.clamp(0.85, 1.35);
                            if et_primary_button(
                                ui,
                                "DEPLOY — JOIN MATCH",
                                egui::vec2(174.0 * btn_scale, 24.0 * btn_scale),
                            )
                            .clicked()
                            {
                                trigger_deploy = true;
                            }
                            let hint_size = 11.5 * text_scale;
                            if enter_unbound {
                                crate::ui::input_hints::render_input_hint(
                                    ui, "ENTER", "Deploy", hint_size,
                                );
                            }
                            crate::ui::input_hints::render_input_hint(
                                ui,
                                &keys.limbo,
                                "Limbo",
                                hint_size,
                            );
                        });
                    });
            });
        if trigger_deploy {
            if let Some(join_flow) = deploy.join_flow.as_deref_mut() {
                join_flow.reopen_for_deploy();
            }
            if let Some(overlays) = deploy.overlays.as_deref_mut() {
                overlays.show_join_flow = true;
            }
        }
    }
    if let Some(status) = &text.status {
        let status_r = vs.to_screen(
            crate::ui::virtual_screen::VRect::new(250.0, 421.0, 140.0, 24.0),
            crate::ui::virtual_screen::HAnchor::Center,
            crate::ui::virtual_screen::VAnchor::Bottom,
        );
        egui::Area::new(egui::Id::new("etgold_spectator_status"))
            .order(egui::Order::Background)
            .interactable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, status_r.y))
            .show(ctx, |ui| {
                frame_style.show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(status)
                            .size(16.0 * text_scale)
                            .color(egui::Color32::WHITE)
                            .strong(),
                    );
                });
            });
    }

    // cg_drawSpectatorNames / cg_shoutcastDrawHealth.
    let mode = cvars.0.get_i32("cg_drawSpectatorNames").unwrap_or(2);
    let sc_health = if view.shoutcaster {
        cvars.0.get_i32("cg_shoutcastDrawHealth").unwrap_or(0)
    } else {
        0
    };
    if !draw_float_info(&view) || (mode <= 0 && sc_health <= 0) {
        return;
    }
    let state = &session.cgame.state;
    let ps = session.cgame.interpolator.snap().map(|s| &s.player_state);
    let Some((camera, cam_xf)) = cameras.iter().find(|(c, _)| c.is_active) else {
        return;
    };
    let window_scale = windows.single().map_or(1.0, Window::scale_factor);
    let to_points = window_scale / ctx.pixels_per_point();
    let painter = ctx.layer_painter(egui::LayerId::background());
    for ev in &frame.output.render {
        let CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            e_type,
            ..
        } = ev
        else {
            continue;
        };
        if *e_type != ET_PLAYER || *entity_num == view.ps_client_num {
            continue;
        }
        let Some(player) = session.cgame.state.players.get(entity_num) else {
            continue;
        };
        if player.team == CgTeam::Spectator {
            continue;
        }
        let head = crate::vfx::et_pos_to_bevy(*origin + glam::Vec3::Z * NAMEPLATE_HEIGHT);
        let Ok(pos) = camera.world_to_viewport(cam_xf, head) else {
            continue;
        };
        let mut anchor = egui::pos2(pos.x * to_points, pos.y * to_points);
        let health = player_health(ps, &state.team_info, *entity_num);
        // cg_shoutcastDrawHealth 2: team-coloured health bar (`CG_PlayerFloatBar`).
        if sc_health == 2 {
            let frac = health_fraction(health, player_max_health(&state.players, *entity_num));
            let bar =
                egui::Rect::from_min_size(anchor - egui::vec2(20.0, 5.0), egui::vec2(40.0, 5.0));
            painter.rect_filled(bar, 0.0, egui::Color32::BLACK);
            let fill = if player.team == CgTeam::Axis {
                egui::Color32::RED
            } else {
                egui::Color32::BLUE
            };
            painter.rect_filled(
                egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * frac, bar.height())),
                0.0,
                fill,
            );
            anchor.y -= 7.0;
        }
        let Some(label) = float_text(&player.name, mode, sc_health, player.team, health) else {
            continue;
        };
        let galley = ctx.fonts_mut(|fonts| {
            fonts.layout_job(quake_colored_layout_job(
                &label,
                egui::FontId::proportional(13.0),
                egui::Color32::WHITE,
            ))
        });
        let at = anchor - egui::vec2(galley.size().x * 0.5, galley.size().y);
        painter.galley(at, galley, egui::Color32::WHITE);
    }
}

/// Spectator / death-state HUD plugin.
pub struct SpectatorHudPlugin;

impl Plugin for SpectatorHudPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SpectatorHudState>()
            .add_systems(Startup, register_spectator_cvars_system)
            .add_systems(
                Update,
                (
                    handle_spechelp_command_system.after(CmdSystems::Execute),
                    spectator_deploy_shortcut_system
                        .before(crate::ui::sync_gameplay_input_capture_system),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_spectator_hud_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOLLOW: i32 = 0x1000;
    const LIMBO: i32 = 0x4000;

    fn keys() -> SpectatorKeys {
        SpectatorKeys::default()
    }

    fn view() -> SpectatorView {
        SpectatorView {
            local_client_num: 0,
            ps_client_num: 0,
            health: 100,
            ps_team: 1,
            local_team: CgTeam::Axis,
            followed_name: "^1Bob".to_owned(),
            respawns_left: -1,
            respawns_penalty: -1,
            local_reinf_secs: 7,
            followed_reinf_secs: 5,
            followed_deploy_secs: 30,
            ..SpectatorView::default()
        }
    }

    #[test]
    fn alive_player_sees_nothing() {
        assert_eq!(
            spectator_hud_text(&view(), &keys(), true),
            SpectatorHudText::default()
        );
    }

    #[test]
    fn spectator_following_shows_name_and_help() {
        let v = SpectatorView {
            ps_client_num: 4,
            pm_flags: FOLLOW,
            local_team: CgTeam::Spectator,
            ..view()
        };
        let t = spectator_hud_text(&v, &keys(), true);
        assert_eq!(t.follow, ["Following ^1Bob"]);
        // The followed player's ps carries their team, so the spectator help is hidden.
        assert!(t.help.is_empty());
        assert!(t.limbo.is_empty());

        let free = SpectatorView {
            ps_team: TEAM_SPECTATOR,
            local_team: CgTeam::Spectator,
            ..view()
        };
        let t = spectator_hud_text(&free, &keys(), true);
        assert_eq!(t.status.as_deref(), Some("SPECTATOR"));
        assert_eq!(t.help.len(), 3);
        assert_eq!(t.help[1], "Press MOUSE1 to follow next player");
        assert!(draw_spectator_names(&free, 2));
        assert!(!draw_spectator_names(&free, 0));
        assert!(!draw_spectator_names(&view(), 2));
    }

    #[test]
    fn spec_help_zero_hides_the_help() {
        let free = SpectatorView {
            ps_team: TEAM_SPECTATOR,
            ..view()
        };
        assert!(spectator_hud_text(&free, &keys(), false).help.is_empty());
    }

    #[test]
    fn wounded_shows_tapout_prompt_and_countdown() {
        let v = SpectatorView {
            health: 0,
            ..view()
        };
        let t = spectator_hud_text(&v, &keys(), true);
        assert_eq!(t.limbo, ["Waiting for medic · Deploying in ^37s"]);
        assert_eq!(
            t.limbo_hint,
            Some(("SPACE".to_owned(), "Reinforce".to_owned()))
        );

        let urgent = SpectatorView {
            health: 0,
            local_reinf_secs: 2,
            ..view()
        };
        assert_eq!(
            spectator_hud_text(&urgent, &keys(), true).limbo,
            ["Waiting for medic · Deploying in ^12s"]
        );

        let last = SpectatorView {
            health: 0,
            respawns_left: 0,
            ..view()
        };
        let t = spectator_hud_text(&last, &keys(), true);
        assert_eq!(t.limbo, ["Waiting for medic · No reinforcements"]);
        assert_eq!(
            t.limbo_hint,
            Some(("SPACE".to_owned(), "Tap out".to_owned()))
        );

        let lms = SpectatorView {
            health: 0,
            lms: true,
            ..view()
        };
        let t = spectator_hud_text(&lms, &keys(), true);
        assert_eq!(t.limbo, ["Waiting for medic"]);
        assert_eq!(t.limbo_hint, None);
    }

    #[test]
    fn limbo_follow_shows_deploy_countdown() {
        let v = SpectatorView {
            health: 0,
            ps_client_num: 3,
            pm_flags: FOLLOW | LIMBO,
            ..view()
        };
        let t = spectator_hud_text(&v, &keys(), true);
        assert_eq!(
            t.follow,
            ["Deploying in ^35 ^*seconds", "(Following ^1Bob^*)"]
        );
        assert!(t.limbo.is_empty());
        assert_eq!(t.help.len(), 3);

        let bonus = SpectatorView {
            respawns_left: 0,
            respawns_penalty: 1,
            ..v.clone()
        };
        assert_eq!(
            spectator_hud_text(&bonus, &keys(), true).follow[0],
            "Bonus Life! Deploying in ^335 ^*seconds"
        );
        let none = SpectatorView {
            respawns_left: 0,
            ..v
        };
        assert_eq!(
            spectator_hud_text(&none, &keys(), true).follow[0],
            "No more deployments this round"
        );
    }

    #[test]
    fn multiview_help_and_viewing_line() {
        let free = SpectatorView {
            ps_team: TEAM_SPECTATOR,
            local_team: CgTeam::Spectator,
            mv_allowed: true,
            ..view()
        };
        let t = spectator_hud_text(&free, &keys(), true);
        assert_eq!(t.help.len(), 4);
        assert_eq!(t.help[3], "Press (mvactivate) to activate multiview mode");
        let mv = SpectatorView {
            mv_active: true,
            mv_viewing: Some("^1Bob".to_owned()),
            pm_flags: FOLLOW,
            ..free
        };
        let t = spectator_hud_text(&mv, &keys(), true);
        assert_eq!(t.help[3], "Press (mvactivate) to disable multiview mode");
        assert_eq!(t.follow, ["Viewing ^1Bob"]);
    }

    #[test]
    fn shoutcasters_get_no_help_but_float_health() {
        let caster = SpectatorView {
            ps_client_num: 4,
            pm_flags: FOLLOW,
            local_team: CgTeam::Spectator,
            shoutcaster: true,
            ..view()
        };
        let t = spectator_hud_text(&caster, &keys(), true);
        assert!(t.help.is_empty());
        assert!(t.follow.is_empty());
        // Following as a shoutcaster still draws floating info; plain followers do not.
        assert!(draw_float_info(&caster));
        assert!(!draw_float_info(&SpectatorView {
            shoutcaster: false,
            ..caster
        }));

        assert_eq!(
            float_text("^1Bob", 2, 0, CgTeam::Axis, 80).as_deref(),
            Some("^1Bob")
        );
        assert_eq!(
            float_text("^1Bob", 1, 1, CgTeam::Axis, 80).as_deref(),
            Some("Bob ^180hp")
        );
        assert_eq!(
            float_text("Al", 0, 1, CgTeam::Allies, 55).as_deref(),
            Some("^$55hp")
        );
        assert_eq!(float_text("Al", 0, 2, CgTeam::Allies, 55), None);
        assert_eq!(float_text("Al", 0, 0, CgTeam::Allies, 55), None);
    }

    #[test]
    fn nameplates_follow_cg_draw_spectator_names() {
        assert_eq!(nameplate_text("^1Bo^7b", 1), "Bob");
        assert_eq!(nameplate_text("^1Bo^7b", 2), "^1Bo^7b");
    }

    #[test]
    fn spectator_deploy_prompt_shows_only_for_live_non_shoutcaster_spectators() {
        let free_spec = SpectatorView {
            ps_team: TEAM_SPECTATOR,
            local_team: CgTeam::Spectator,
            ..view()
        };
        let follow_spec = SpectatorView {
            ps_client_num: 4,
            pm_flags: FOLLOW,
            ps_team: 1,
            local_team: CgTeam::Spectator,
            ..view()
        };
        assert!(show_spectator_deploy_prompt(&free_spec, true, false));
        assert!(show_spectator_deploy_prompt(&follow_spec, true, false));
        assert!(!show_spectator_deploy_prompt(&free_spec, false, false));
        assert!(!show_spectator_deploy_prompt(&free_spec, true, true));

        let caster = SpectatorView {
            shoutcaster: true,
            ..free_spec
        };
        assert!(!show_spectator_deploy_prompt(&caster, true, false));
        assert!(!show_spectator_deploy_prompt(&view(), true, false));
    }
}
