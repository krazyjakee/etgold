//! Spectator and death-state HUD (ET:Legacy `cg_draw.c` `CG_DrawFollow`, `CG_DrawSpectator`,
//! `CG_DrawSpectatorMessage`, `CG_DrawLimboMessage`) plus spectator nameplates
//! (`cg_drawSpectatorNames`) and the `cg_specHelp` / `spechelp` key help.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::{CGameRenderEvent, GT_WOLF_LMS, Team as CgTeam};
use etgold_cvar::{CvarFlags, CvarRegistry, strip_colors};
use etgold_physics::{PERS_TEAM, PmFlags, STAT_HEALTH, TEAM_SPECTATOR};

use crate::audio::announcer::reinforce_seconds;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::ET_PLAYER;
use crate::cmd::{CmdSystems, LocalCommandEvent};
use crate::input::KeyBindTable;
use crate::render::SkyPortalCamera;
use crate::ui::CvarStore;
use crate::ui::theme::quake_colored_layout_job;

/// `persEnum_t::PERS_RESPAWNS_LEFT` (`-1` = unlimited).
pub const PERS_RESPAWNS_LEFT: usize = 7;
/// `persEnum_t::PERS_RESPAWNS_PENALTY`.
pub const PERS_RESPAWNS_PENALTY: usize = 8;
/// Nameplate height above the player origin (`CG_PlayerFloatText`, head + 8).
const NAMEPLATE_HEIGHT: f32 = 64.0;

/// `(name, ET:Legacy default)` spectator HUD cvars (`CVAR_ARCHIVE`).
pub const SPECTATOR_CVARS: &[(&str, &str)] = &[("cg_specHelp", "1"), ("cg_drawSpectatorNames", "2")];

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
}

impl Default for SpectatorKeys {
    fn default() -> Self {
        Self {
            limbo: "ESCAPE".to_owned(),
            attack: "MOUSE1".to_owned(),
            weapalt: "MOUSE2".to_owned(),
            moveup: "SPACE".to_owned(),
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
        let limbo = binds
            .key_for_command("openlimbomenu")
            .map_or_else(|| "ESCAPE".to_owned(), |k| k.to_quake_name().to_ascii_uppercase());
        Self {
            limbo,
            attack: key("+attack"),
            weapalt: key("weapalt"),
            moveup: key("+moveup"),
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
    /// `CG_DrawSpectatorMessage`: key help (hidden by `cg_specHelp 0` / `spechelp`).
    pub help: Vec<String>,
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

    // CG_DrawSpectatorMessage.
    if show_help && (view.in_limbo() || view.is_spectator()) {
        text.help = vec![
            format!("Press {} to open Limbo Menu", keys.limbo),
            format!("Press {} to follow next player", keys.attack),
            format!("Press {} to follow previous player", keys.weapalt),
        ];
    }

    // CG_DrawFollow.
    if view.is_following() {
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
            text.limbo
                .push("You are wounded and waiting for a medic.".to_owned());
        } else {
            text.limbo.push(if view.respawns_left == 0 {
                "No more reinforcements this round.".to_owned()
            } else {
                let n = view.local_reinf_secs;
                let color = if n > 2 { "^3" } else { "^1" };
                format!("Deploying in {color}{n} ^*{}", seconds(n))
            });
            text.limbo
                .push("You are wounded and waiting for a medic.".to_owned());
            text.limbo.push(format!(
                "Press {} to go into reinforcement queue.",
                keys.moveup
            ));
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

fn decode_view(session: &ClientGameSession, cg_time_ms: i32) -> Option<SpectatorView> {
    let cgame = &session.cgame;
    let ps = &cgame.interpolator.snap()?.player_state;
    let state = &cgame.state;
    let mi = &state.match_info;
    let pers = |i: usize| ps.persistant.get(i).copied().map_or(0, i32::from);
    let team_of = |num: i32| state.players.get(&num).map_or(CgTeam::Spectator, |p| p.team);
    let reinf = |team: CgTeam| {
        let (interval, offset) = match team {
            CgTeam::Axis => (mi.axis_reinforce_interval_ms, mi.axis_reinforce_offset_ms),
            CgTeam::Allies => (mi.allies_reinforce_interval_ms, mi.allies_reinforce_offset_ms),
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
        ui.label(quake_colored_layout_job(
            line,
            egui::FontId::proportional(size),
            egui::Color32::WHITE,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn render_spectator_hud_system(
    mut contexts: EguiContexts,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    binds: Res<KeyBindTable>,
    hud_state: Res<SpectatorHudState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform), (With<Camera3d>, Without<SkyPortalCamera>)>,
) {
    if !frame.active {
        return;
    }
    let Some(view) = decode_view(&session, frame.cg_time_ms) else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let show_help = cvars.0.get_i32("cg_specHelp").unwrap_or(1) > 0 && !hud_state.help_hidden;
    let keys = SpectatorKeys::from_binds(&binds);
    let text = spectator_hud_text(&view, &keys, show_help);
    let screen = ctx.content_rect();
    let sx = screen.width() / 640.0;
    let sy = screen.height() / 480.0;
    let frame_style = egui::Frame::new()
        .fill(egui::Color32::from_black_alpha(110))
        .inner_margin(egui::Margin::same(4));

    // Follow / limbo text and key help share the left column (`followtext` at 4,124).
    let left: Vec<&[String]> = [&text.follow[..], &text.limbo[..], &text.help[..]]
        .into_iter()
        .filter(|b| !b.is_empty())
        .collect();
    if !left.is_empty() {
        egui::Area::new(egui::Id::new("etgold_spectator_text"))
            .order(egui::Order::Background)
            .interactable(false)
            .fixed_pos(egui::pos2(4.0 * sx, 124.0 * sy))
            .show(ctx, |ui| {
                for block in left {
                    frame_style.show(ui, |ui| text_block(ui, block, 14.0 * sy.max(0.75)));
                    ui.add_space(4.0);
                }
            });
    }
    if let Some(status) = &text.status {
        egui::Area::new(egui::Id::new("etgold_spectator_status"))
            .order(egui::Order::Background)
            .interactable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 421.0 * sy))
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(status)
                        .size(18.0 * sy.max(0.75))
                        .color(egui::Color32::WHITE)
                        .strong(),
                );
            });
    }

    // cg_drawSpectatorNames.
    let mode = cvars.0.get_i32("cg_drawSpectatorNames").unwrap_or(2);
    if !draw_spectator_names(&view, mode) {
        return;
    }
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
        let galley = ctx.fonts_mut(|fonts| {
            fonts.layout_job(quake_colored_layout_job(
                &nameplate_text(&player.name, mode),
                egui::FontId::proportional(13.0),
                egui::Color32::WHITE,
            ))
        });
        let at = egui::pos2(pos.x * to_points, pos.y * to_points)
            - egui::vec2(galley.size().x * 0.5, galley.size().y);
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
                handle_spechelp_command_system.after(CmdSystems::Execute),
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
        assert_eq!(spectator_hud_text(&view(), &keys(), true), SpectatorHudText::default());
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
        assert_eq!(
            t.limbo,
            [
                "Deploying in ^37 ^*seconds",
                "You are wounded and waiting for a medic.",
                "Press SPACE to go into reinforcement queue.",
            ]
        );
        let last = SpectatorView {
            health: 0,
            respawns_left: 0,
            ..view()
        };
        assert_eq!(
            spectator_hud_text(&last, &keys(), true).limbo[0],
            "No more reinforcements this round."
        );
        let lms = SpectatorView {
            health: 0,
            lms: true,
            ..view()
        };
        assert_eq!(
            spectator_hud_text(&lms, &keys(), true).limbo,
            ["You are wounded and waiting for a medic."]
        );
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
        assert_eq!(t.follow, ["Deploying in ^35 ^*seconds", "(Following ^1Bob^*)"]);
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
    fn nameplates_follow_cg_draw_spectator_names() {
        assert_eq!(nameplate_text("^1Bo^7b", 1), "Bob");
        assert_eq!(nameplate_text("^1Bo^7b", 2), "^1Bo^7b");
    }
}
