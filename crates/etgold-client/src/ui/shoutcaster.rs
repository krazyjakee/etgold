//! Shoutcaster overlay (ET:Legacy `cg_shoutcastoverlay.c`): team name / score bars with
//! the `cg_shoutcastTeamName*` / `cg_shoutcastTeamScore*` overrides, both teams' player lists
//! with health, F1-F12 shoutcaster follow keys (`scfollow`), the `sc*` score commands and
//! `cg_shoutcastGrenadeTrail` grenade trails. Health above players (`cg_shoutcastDrawHealth`)
//! is drawn with the spectator nameplates in `ui/spectator.rs`.
//!
//! `sclogin` / `sclogout` are server game commands forwarded by `bridge/cgame_cmds.rs`; the
//! shoutcaster flag comes from `CS_PLAYERS` `sc` ([`etgold_cgame::CastInfo`]).

use std::collections::{HashMap, VecDeque};

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::shoutcast::{
    SCORE_COMMANDS, SHOUTCAST_CVARS, SHOUTCAST_FOLLOW_SLOTS, ScoreCommand, ShoutcastOverrides,
    class_tag, follow_command, grenade_trail_color, grenade_trail_enabled, health_fraction,
    player_health, player_max_health, team_list,
};
use etgold_cgame::{CGameRenderEvent, Team as CgTeam};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use etgold_cgame::bg_public::ET_MISSILE;
use crate::cmd::{
    CmdContext, CmdSystems, CommandRegistry, ForwardToServerCommand, LocalCommandEvent,
};
use crate::input::{BindKeyInput, GameplayKeyGate, InputSets};
use crate::render::SkyPortalCamera;
use crate::render::coords::et_to_bevy_pos;
use crate::render::multiview::MultiviewCamera;
use crate::ui::command_map::register_local_command;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{CvarStore, HudViewModel, UiOverlays};
use crate::ui::theme::quake_colored_layout_job;
use crate::ui::virtual_screen::{VRect, VirtualScreen};

/// Stock rectangles of the shoutcaster HUD components (`CG_setDefaultHudValues`).
pub const SC_TEAM_NAMES_AXIS: VRect = VRect::new(100.0, 12.0, 190.0, 30.0);
/// See [`SC_TEAM_NAMES_AXIS`].
pub const SC_TEAM_NAMES_ALLIES: VRect = VRect::new(350.0, 12.0, 190.0, 30.0);
/// See [`SC_TEAM_NAMES_AXIS`].
pub const SC_PLAYER_LIST_AXIS: VRect = VRect::new(15.0, 300.0, 142.0, 168.0);
/// See [`SC_TEAM_NAMES_AXIS`].
pub const SC_PLAYER_LIST_ALLIES: VRect = VRect::new(483.0, 300.0, 142.0, 168.0);
/// Default `cg_railTrailTime` (trail lifetime in ms).
const TRAIL_TIME_MS: f64 = 600.0;

/// Follow-by-slot command (bindable form of the F1-F12 shoutcaster keys).
pub const SC_FOLLOW_COMMAND: (&str, &str) = (
    "scfollow",
    "Shoutcaster: follows list slot 1-12 (F1-F6 Axis, F7-F12 Allies).",
);

/// Reads the override cvars.
#[must_use]
pub fn read_overrides(reg: &CvarRegistry) -> ShoutcastOverrides {
    ShoutcastOverrides {
        red_name: reg
            .get_str("cg_shoutcastTeamNameRed")
            .unwrap_or("Axis")
            .to_owned(),
        blue_name: reg
            .get_str("cg_shoutcastTeamNameBlue")
            .unwrap_or("Allies")
            .to_owned(),
        red_score: reg.get_i32("cg_shoutcastTeamScoreRed").unwrap_or(0),
        blue_score: reg.get_i32("cg_shoutcastTeamScoreBlue").unwrap_or(0),
    }
}

/// Runs a `sc*` score / label command against the cvars; `false` if `name` is not one.
pub fn apply_score_command(reg: &mut CvarRegistry, name: &str) -> bool {
    let Some(cmd) = ScoreCommand::parse(name) else {
        return false;
    };
    let mut o = read_overrides(reg);
    o.apply(cmd);
    let _ = reg.set("cg_shoutcastTeamNameRed", &o.red_name);
    let _ = reg.set("cg_shoutcastTeamNameBlue", &o.blue_name);
    let _ = reg.set("cg_shoutcastTeamScoreRed", &o.red_score.to_string());
    let _ = reg.set("cg_shoutcastTeamScoreBlue", &o.blue_score.to_string());
    true
}

/// Registers the shoutcaster cvars.
pub fn register_shoutcaster_cvars(reg: &mut CvarRegistry) {
    for &(name, default) in SHOUTCAST_CVARS {
        let _ = reg.register(name, default, CvarFlags::ARCHIVE);
    }
}

fn cmd_sc_score(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    apply_score_command(&mut *ctx.cvars, args.argv(0));
}

fn register_shoutcaster_system(
    registry: Option<ResMut<CommandRegistry>>,
    cvars: Option<ResMut<CvarStore>>,
) {
    if let Some(mut cvars) = cvars {
        register_shoutcaster_cvars(&mut cvars.0);
    }
    if let Some(mut reg) = registry {
        for (name, desc) in SCORE_COMMANDS {
            reg.remove(name);
            reg.add(name, desc, cmd_sc_score);
        }
        register_local_command(&mut reg, SC_FOLLOW_COMMAND.0, SC_FOLLOW_COMMAND.1);
    }
}

/// F-key follow slot (`K_F1..K_F12` in `CG_ShoutcastCheckExecKey`).
#[must_use]
pub fn fkey_slot(key: KeyCode) -> Option<usize> {
    const KEYS: [KeyCode; SHOUTCAST_FOLLOW_SLOTS] = [
        KeyCode::F1,
        KeyCode::F2,
        KeyCode::F3,
        KeyCode::F4,
        KeyCode::F5,
        KeyCode::F6,
        KeyCode::F7,
        KeyCode::F8,
        KeyCode::F9,
        KeyCode::F10,
        KeyCode::F11,
        KeyCode::F12,
    ];
    KEYS.iter().position(|&k| k == key).map(|i| i + 1)
}

/// Shoutcaster runtime state.
#[derive(Resource, Debug, Default)]
pub struct ShoutcasterState {
    /// Local client is a shoutcaster in game (F1-F12 follow keys are live; the key binding
    /// layer should skip F1-F12 binds while set, like `CGAME_EVENT_SHOUTCAST`).
    pub follow_keys_active: bool,
    trails: HashMap<i32, GrenadeTrail>,
}

#[derive(Debug)]
struct GrenadeTrail {
    color: egui::Color32,
    points: VecDeque<(f64, glam::Vec3)>,
}

fn is_local_shoutcaster(session: &ClientGameSession) -> bool {
    let state = &session.cgame.state;
    state.cast.is_shoutcaster(state.local_client_num)
}

fn is_live_shoutcaster(session: &ClientGameSession, frame: &LiveFrame) -> bool {
    frame.active && session.is_connected() && is_local_shoutcaster(session)
}

/// Whether a shoutcaster's F1-F12 follow players this frame: never while the console, chat, Esc
/// / Limbo menu, a modal or the quick-message menu owns the keyboard.
fn follow_keys_active(caster: bool, gate: &GameplayKeyGate<'_>) -> bool {
    caster && gate.keys_free()
}

/// [`InputSets::Gate`]: decides [`ShoutcasterState::follow_keys_active`] before
/// `poll_input_system` reads it, and follows players on F1-F12 (`CG_Shoutcast_KeyHandling`).
fn shoutcaster_follow_keys_system(
    session: Res<ClientGameSession>,
    frame: Res<LiveFrame>,
    gate: GameplayKeyGate<'_>,
    keys: Option<Res<BindKeyInput>>,
    mut sc: ResMut<ShoutcasterState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    let active = follow_keys_active(is_live_shoutcaster(&session, &frame), &gate);
    if sc.follow_keys_active != active {
        sc.follow_keys_active = active;
    }
    let (true, Some(keys)) = (active, keys) else {
        return;
    };
    let players = &session.cgame.state.players;
    for key in keys.keys.get_just_pressed() {
        if let Some(text) = fkey_slot(*key).and_then(|slot| follow_command(players, slot)) {
            forward.write(ForwardToServerCommand(text));
        }
    }
}

/// `scfollow <slot>`.
fn shoutcaster_follow_command_system(
    mut reader: MessageReader<LocalCommandEvent>,
    session: Res<ClientGameSession>,
    frame: Res<LiveFrame>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    let caster = is_live_shoutcaster(&session, &frame);
    for ev in reader.read() {
        if ev.name() != SC_FOLLOW_COMMAND.0 || !caster {
            continue;
        }
        if let Ok(slot) = ev.0.argv(1).trim().parse::<usize>()
            && let Some(text) = follow_command(&session.cgame.state.players, slot)
        {
            forward.write(ForwardToServerCommand(text));
        }
    }
}

fn team_bar_color(team: CgTeam, alpha: u8) -> egui::Color32 {
    match team {
        CgTeam::Axis => egui::Color32::from_rgba_unmultiplied(191, 33, 33, alpha),
        _ => egui::Color32::from_rgba_unmultiplied(33, 66, 191, alpha),
    }
}

/// One player-list row: `(F-key label, class tag + name, health text)`.
#[must_use]
pub fn player_row_text(
    slot: usize,
    class: etgold_cgame::PlayerClass,
    name: &str,
    health: i32,
) -> (String, String, String) {
    let health = if health > 0 {
        format!("^7{health}")
    } else {
        "^1DEAD".to_owned()
    };
    (
        format!("F{slot}"),
        format!("{} ^7{name}", class_tag(class)),
        health,
    )
}

/// Resolves the active HUD scale (`cg_hudScale` cvar / [`HudViewModel::hud_scale`]) so the
/// shoutcaster overlay matches `hud_editor` when `cg_hudScale != 1.0`.
#[must_use]
pub fn shoutcaster_hud_scale(cvars: &CvarRegistry, hud: Option<&HudViewModel>) -> f32 {
    let cvar = cvars
        .get_f32("cg_hudScale")
        .filter(|s| s.is_finite() && *s > 0.0);
    let vm = hud
        .map(|h| h.hud_scale)
        .filter(|s| s.is_finite() && *s > 0.0);
    match (cvar, vm) {
        (Some(c), _) if (c - 1.0).abs() > f32::EPSILON => c,
        (_, Some(v)) if (v - 1.0).abs() > f32::EPSILON => v,
        (Some(c), _) => c,
        (None, Some(v)) => v,
        (None, None) => 1.0,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_shoutcaster_overlay_system(
    mut contexts: EguiContexts,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    hud: Option<Res<HudViewModel>>,
    overlays: Res<UiOverlays>,
    layout: Option<Res<HudLayout>>,
    time: Res<Time<Real>>,
    mut sc: ResMut<ShoutcasterState>,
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
) {
    let caster = frame.active && is_local_shoutcaster(&session);
    let now = time.elapsed_secs_f64() * 1000.0;
    let trails_on = frame.active
        && grenade_trail_enabled(
            is_local_shoutcaster(&session),
            cvars.0.cheats_enabled(),
            cvars.0.get_i32("cg_shoutcastGrenadeTrail").unwrap_or(0),
        );
    if trails_on || !sc.trails.is_empty() {
        update_trails(
            &mut sc,
            &frame,
            trails_on,
            now,
            cvars.0.get_f32("cg_railTrailTime"),
        );
    }
    if !caster && sc.trails.is_empty() {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = shoutcaster_hud_scale(&cvars.0, hud.as_deref());
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_shoutcaster"),
    ));

    // Grenade trails in the main view (viewport pixels -> egui points like the nameplates).
    let to_points = windows.single().map_or(1.0, Window::scale_factor) / ctx.pixels_per_point();
    if let Some((camera, cam_xf)) = cameras.iter().find(|(c, _)| c.is_active) {
        for trail in sc.trails.values() {
            let pts: Vec<egui::Pos2> = trail
                .points
                .iter()
                .filter_map(|(_, p)| {
                    camera
                        .world_to_viewport(cam_xf, et_to_bevy_pos(*p))
                        .ok()
                })
                .map(|v| egui::pos2(v.x * to_points, v.y * to_points))
                .collect();
            if pts.len() >= 2 {
                painter.add(egui::Shape::line(pts, egui::Stroke::new(2.0, trail.color)));
            }
        }
    }

    let draw_2d = layout.as_ref().is_none_or(|l| l.draw_2d);
    if !caster || !draw_2d || overlays.show_scoreboard || overlays.show_limbo {
        return;
    }
    let place = |name: &str, rect: VRect| {
        let anchor = layout
            .as_ref()
            .map_or(Some(crate::ui::hud::HudAnchor::auto(rect)), |l| {
                l.place(name, rect)
            })?;
        let r = vs.to_screen(anchor.rect, anchor.h, anchor.v);
        Some(egui::Rect::from_min_size(
            content.min + egui::vec2(r.x, r.y),
            egui::vec2(r.w, r.h),
        ))
    };
    let text = |pos: egui::Pos2, align: egui::Align2, s: &str, size: f32| {
        let galley = ctx.fonts_mut(|f| {
            f.layout_job(quake_colored_layout_job(
                s,
                egui::FontId::proportional(size),
                egui::Color32::WHITE,
            ))
        });
        painter.galley(
            align.anchor_size(pos, galley.size()).min,
            galley,
            egui::Color32::WHITE,
        );
    };

    // Team name / score bars.
    let overrides = read_overrides(&cvars.0);
    for (team, name, rect) in [
        (CgTeam::Axis, "scTeamNamesAxis", SC_TEAM_NAMES_AXIS),
        (CgTeam::Allies, "scTeamNamesAllies", SC_TEAM_NAMES_ALLIES),
    ] {
        let Some(r) = place(name, rect) else {
            continue;
        };
        painter.rect_filled(r, 0.0, egui::Color32::from_black_alpha(180));
        painter.rect_stroke(
            r,
            0.0,
            egui::Stroke::new(2.0, team_bar_color(team, 255)),
            egui::StrokeKind::Inside,
        );
        text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            &overrides.label_text(team),
            vs.px(14.0),
        );
    }

    // Player lists with health.
    let state = &session.cgame.state;
    let ps = session.cgame.interpolator.snap().map(|s| &s.player_state);
    let followed = ps.map(|p| p.client_num);
    for (team, name, rect, first_slot) in [
        (CgTeam::Axis, "scPlayerListAxis", SC_PLAYER_LIST_AXIS, 1),
        (
            CgTeam::Allies,
            "scPlayerListAllies",
            SC_PLAYER_LIST_ALLIES,
            7,
        ),
    ] {
        let Some(r) = place(name, rect) else {
            continue;
        };
        let row_h = r.height() / 6.0;
        for (i, client) in team_list(&state.players, team).into_iter().enumerate() {
            let Some(p) = state.players.get(&client) else {
                continue;
            };
            let row = egui::Rect::from_min_size(
                r.min + egui::vec2(0.0, row_h * i as f32),
                egui::vec2(r.width(), row_h - 1.0),
            );
            let health = player_health(ps, &state.team_info, client);
            let frac = health_fraction(health, player_max_health(&state.players, client));
            painter.rect_filled(row, 0.0, egui::Color32::from_black_alpha(178));
            let bar = egui::Rect::from_min_size(
                egui::pos2(row.min.x, row.max.y - row_h * 0.2),
                egui::vec2(row.width() * frac, row_h * 0.2),
            );
            painter.rect_filled(bar, 0.0, team_bar_color(team, 200));
            if followed == Some(client) {
                painter.rect_stroke(
                    row,
                    0.0,
                    egui::Stroke::new(1.5, egui::Color32::YELLOW),
                    egui::StrokeKind::Inside,
                );
            }
            let (key, label, hp) = player_row_text(first_slot + i, p.class, &p.name, health);
            let size = (row_h * 0.45).max(8.0);
            let mid = egui::pos2(row.min.x + 3.0, row.min.y + row_h * 0.4);
            text(
                mid,
                egui::Align2::LEFT_CENTER,
                &format!("^3{key} {label}"),
                size,
            );
            text(
                egui::pos2(row.max.x - 3.0, mid.y),
                egui::Align2::RIGHT_CENTER,
                &hp,
                size,
            );
        }
    }
}

/// Tracks grenade positions (`CG_GrenadeTrail` with `cg_shoutcastGrenadeTrail`).
fn update_trails(
    sc: &mut ShoutcasterState,
    frame: &LiveFrame,
    on: bool,
    now: f64,
    trail_ms: Option<f32>,
) {
    if !on {
        sc.trails.clear();
        return;
    }
    let life = trail_ms
        .filter(|t| *t > 0.0)
        .map_or(TRAIL_TIME_MS, f64::from);
    for ev in &frame.output.render {
        let CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            e_type,
            weapon: Some(weapon),
            ..
        } = ev
        else {
            continue;
        };
        if *e_type != ET_MISSILE {
            continue;
        }
        let Some([r, g, b]) = grenade_trail_color(*weapon) else {
            continue;
        };
        let trail = sc
            .trails
            .entry(*entity_num)
            .or_insert_with(|| GrenadeTrail {
                color: egui::Color32::from_rgb(
                    (r * 255.0) as u8,
                    (g * 255.0) as u8,
                    (b * 255.0) as u8,
                ),
                points: VecDeque::new(),
            });
        if trail
            .points
            .back()
            .is_none_or(|(_, p)| p.distance_squared(*origin) > 1.0)
        {
            trail.points.push_back((now, *origin));
        }
    }
    sc.trails.retain(|_, t| {
        while t.points.front().is_some_and(|(at, _)| now - at > life) {
            t.points.pop_front();
        }
        !t.points.is_empty()
    });
}

/// Shoutcaster overlay plugin.
pub struct ShoutcasterPlugin;

impl Plugin for ShoutcasterPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ShoutcasterState>()
            .add_systems(Startup, register_shoutcaster_system)
            .add_systems(
                Update,
                (
                    shoutcaster_follow_keys_system.in_set(InputSets::Gate),
                    shoutcaster_follow_command_system.after(CmdSystems::Execute),
                ),
            )
            .add_systems(EguiPrimaryContextPass, render_shoutcaster_overlay_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> CvarRegistry {
        let mut reg = CvarRegistry::new();
        register_shoutcaster_cvars(&mut reg);
        reg
    }

    #[test]
    fn score_commands_update_cvars() {
        let mut reg = reg();
        assert!(apply_score_command(&mut reg, "scPlusRedScore"));
        assert!(apply_score_command(&mut reg, "scplusredscore"));
        assert!(apply_score_command(&mut reg, "scMinusBlueScore"));
        assert_eq!(reg.get_i32("cg_shoutcastTeamScoreRed"), Some(2));
        assert_eq!(reg.get_i32("cg_shoutcastTeamScoreBlue"), Some(-1));
        reg.set("cg_shoutcastTeamNameRed", "^1Wolves").unwrap();
        assert!(apply_score_command(&mut reg, "scSwapTeamLabels"));
        assert_eq!(reg.get_str("cg_shoutcastTeamNameRed"), Some("Allies"));
        assert_eq!(reg.get_str("cg_shoutcastTeamNameBlue"), Some("^1Wolves"));
        assert_eq!(reg.get_i32("cg_shoutcastTeamScoreRed"), Some(-1));
        assert_eq!(reg.get_i32("cg_shoutcastTeamScoreBlue"), Some(2));
        assert_eq!(
            read_overrides(&reg).label_text(CgTeam::Allies),
            "2 ^1Wolves"
        );
        assert!(apply_score_command(&mut reg, "scResetBlueScore"));
        assert_eq!(reg.get_i32("cg_shoutcastTeamScoreBlue"), Some(0));
        assert!(!apply_score_command(&mut reg, "scores"));
    }

    #[test]
    fn follow_keys_stay_off_behind_menus_and_quick_messages() {
        use bevy::ecs::system::RunSystemOnce;

        use crate::input::InputState;
        use crate::ui::quickmessage::QuickMessageMenu;

        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<QuickMessageMenu>();
        let active = |app: &mut App, caster: bool| {
            app.world_mut()
                .run_system_once(move |gate: GameplayKeyGate| follow_keys_active(caster, &gate))
                .unwrap()
        };
        // Esc / Limbo menu, console or a modal: gameplay input is not captured.
        assert!(!active(&mut app, true));
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        assert!(active(&mut app, true));
        assert!(
            !active(&mut app, false),
            "only shoutcasters follow with F-keys"
        );
        app.world_mut().resource_mut::<QuickMessageMenu>().open = Some("main".to_owned());
        assert!(!active(&mut app, true));
    }

    #[test]
    fn fkeys_map_to_follow_slots() {
        assert_eq!(fkey_slot(KeyCode::F1), Some(1));
        assert_eq!(fkey_slot(KeyCode::F7), Some(7));
        assert_eq!(fkey_slot(KeyCode::F12), Some(12));
        assert_eq!(fkey_slot(KeyCode::KeyA), None);
    }

    #[test]
    fn player_rows() {
        let (k, l, h) = player_row_text(3, etgold_cgame::PlayerClass::Medic, "^2Doc", 87);
        assert_eq!(
            (k.as_str(), l.as_str(), h.as_str()),
            ("F3", "^7M ^7^2Doc", "^787")
        );
        assert_eq!(
            player_row_text(7, etgold_cgame::PlayerClass::Soldier, "x", 0).2,
            "^1DEAD"
        );
    }

    #[test]
    fn shoutcaster_honors_cg_hud_scale() {
        let mut reg = reg();
        let _ = reg.register_f32("cg_hudScale", 0.75, CvarFlags::ARCHIVE);
        assert!((shoutcaster_hud_scale(&reg, None) - 0.75).abs() < 1e-4);
        let vm = HudViewModel {
            hud_scale: 1.5,
            ..HudViewModel::default()
        };
        let empty = CvarRegistry::new();
        assert!((shoutcaster_hud_scale(&empty, Some(&vm)) - 1.5).abs() < 1e-4);
    }
}
