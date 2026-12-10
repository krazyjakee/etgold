//! `bevy_egui` bot debug & interactive MapGoal authoring inspector HUD + console command helpers
//! (#226).
//!
//! Provides:
//! - `cg_botDebug` & `cg_botDebugRadius` cvars with generation-cached sync (zero string lookups
//!   when cvars are unchanged).
//! - Console commands: `bot draw_nav`, `bot draw_goals`, `bot draw_routes`, `bot draw_paths`,
//!   `bot draw_gates`, `bot draw_offmesh`, `bot draw_los`, `bot draw_brain`, `bot draw_all`,
//!   `bot draw_off`, `bot addgoal`, `bot addroute`, `bot linkroute`, and `debugbot <slot|off>`.
//! - Incoming `bdbg` server-command chunk ingestion into [`BotDebugState`].
//! - Compact collapsible `bevy_egui` inspector panel displaying live `debugbot` telemetry,
//!   layer toggles, and interactive goal/route authoring controls.
//!
//! Zero overhead when disabled: `render_bot_debug_inspector_system` runs behind
//! [`crate::ui::any_egui_overlay_visible`] and early-returns immediately unless
//! [`BotDebugState::is_hud_visible`] is true.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_net::bot_debug::{
    BOT_DEBUG_SERVER_CMD, BotDebugClientRequest, BotDebugLayers, BotGoalAuthorAction,
    DEFAULT_DEBUG_INSPECT_RADIUS, DebugBotSummary, DebugBotVital, MAX_DEBUG_INSPECT_RADIUS,
    MIN_DEBUG_INSPECT_RADIUS, parse_bot_draw_command, sanitize_radius,
};

use crate::bridge::ClientGameSession;
use crate::cmd::{CmdSystems, CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::render::bot_debug::BotDebugState;
use crate::ui::command_map::register_local_command;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::state::{CvarStore, UiScreen};
use crate::ui::stats::UiServerCommand;
use crate::ui::theme::{
    egui_colors, et_button, et_filter_chip, et_ingame_frame, et_primary_button, et_section_label,
};

/// Cvar toggling the native ETGold bot debug overlay (`0`, `1`, `"all"`, or `"nav|goals|paths"`).
pub const CVAR_BOT_DEBUG: &str = "cg_botDebug";
/// Cvar configuring the admin inspection radius around the camera in Quake units.
pub const CVAR_BOT_DEBUG_RADIUS: &str = "cg_botDebugRadius";

/// Authorable MapGoal archetype choices exposed in the inspector quick-authoring strip.
const AUTHOR_GOAL_KINDS: &[&str] = &[
    "camp",
    "defend",
    "attack",
    "snipe",
    "mobilemg42",
    "airstrike",
    "smokebomb",
    "plantmine",
];

/// Local form state for the interactive goal/route authoring strip inside the inspector HUD.
#[derive(Resource, Debug)]
pub struct BotDebugAuthorDraft {
    /// Selected goal kind token from [`AUTHOR_GOAL_KINDS`].
    pub goal_kind: String,
    /// Draft MapGoal name for `+ Place Goal`.
    pub goal_name: String,
    /// Draft MapGoal occupation radius in Quake units.
    pub goal_radius: f32,
    /// Draft `ROUTE_*` node name for `+ Route Node`.
    pub route_name: String,
    /// Draft source goal/node for `Link Route`.
    pub link_from: String,
    /// Draft route branch weight for `Link Route`.
    pub link_weight: f32,
    /// Whether the interactive authoring drawer is expanded.
    pub show_authoring: bool,
}

impl Default for BotDebugAuthorDraft {
    fn default() -> Self {
        Self {
            goal_kind: "defend".to_owned(),
            goal_name: "DEFEND_custom_1".to_owned(),
            goal_radius: 64.0,
            route_name: "ROUTE_flank_1".to_owned(),
            link_from: "DEFEND_custom_1".to_owned(),
            link_weight: 2.0,
            show_authoring: false,
        }
    }
}

/// Bevy plugin wiring bot debug cvars, console commands, `bdbg` server-command ingestion,
/// subscription forwarding, and the `bevy_egui` inspector HUD.
pub struct BotDebugUiPlugin;

impl Plugin for BotDebugUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BotDebugState>()
            .init_resource::<BotDebugAuthorDraft>()
            .add_systems(Startup, register_bot_debug_cvars_and_commands_system)
            .add_systems(
                Update,
                (
                    sync_bot_debug_cvars_system,
                    handle_bot_debug_commands_system.after(CmdSystems::Execute),
                    ingest_bot_debug_server_commands_system,
                    sync_bot_debug_subscription_system,
                )
                    .chain(),
            )
            .add_systems(
                EguiPrimaryContextPass,
                render_bot_debug_inspector_system.run_if(crate::ui::any_egui_overlay_visible),
            );
    }
}

/// Register `cg_botDebug` and `cg_botDebugRadius` cvars into `cvars`.
pub fn register_bot_debug_cvars(cvars: &mut CvarRegistry) {
    let _ = cvars.register(CVAR_BOT_DEBUG, "0", CvarFlags::empty());
    let _ = cvars.register(
        CVAR_BOT_DEBUG_RADIUS,
        &format!("{}", DEFAULT_DEBUG_INSPECT_RADIUS as i32),
        CvarFlags::ARCHIVE,
    );
}

/// Register local console commands (`bot` and `debugbot`) for Tab completion and client-side
/// draw-layer toggles.
pub fn register_bot_debug_commands(registry: &mut CommandRegistry) {
    register_local_command(
        registry,
        "bot",
        "Bot debug overlay toggles (draw_nav, draw_goals, draw_routes, draw_paths, draw_gates, \
         draw_all, draw_off) and live authoring",
    );
    register_local_command(
        registry,
        "debugbot",
        "Select a bot slot to inspect live A* path, LOS rays, and brain telemetry: \
         debugbot <slot|nearest|off>",
    );
}

fn register_bot_debug_cvars_and_commands_system(
    mut cvars: ResMut<CvarStore>,
    mut registry: ResMut<CommandRegistry>,
) {
    register_bot_debug_cvars(&mut cvars.0);
    register_bot_debug_commands(&mut registry);
}

/// Parse a `cg_botDebug` cvar value into `(enabled, layers)`.
///
/// - `"0"` / `"off"` / `""` -> disabled (`BotDebugLayers::NONE`).
/// - `"1"` -> enabled with default inspector layers (`NAV | GATES | GOALS | PATHS | BRAIN`).
/// - `"all"` -> enabled with [`BotDebugLayers::ALL`].
/// - Any layer spec (`"nav|goals|routes"`) or numeric mask -> enabled with those layers.
#[must_use]
pub fn parse_bot_debug_cvar(raw: &str) -> (bool, BotDebugLayers) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("off") {
        return (false, BotDebugLayers::NONE);
    }
    if trimmed == "1" {
        return (
            true,
            BotDebugLayers::NAV
                | BotDebugLayers::GATES
                | BotDebugLayers::OFFMESH
                | BotDebugLayers::GOALS
                | BotDebugLayers::PATHS
                | BotDebugLayers::BRAIN,
        );
    }
    match BotDebugLayers::parse_spec(trimmed) {
        Ok(layers) if !layers.is_empty() => (true, layers),
        _ => (false, BotDebugLayers::NONE),
    }
}

/// Sync `cg_botDebug` and `cg_botDebugRadius` cvars into [`BotDebugState`] using O(1) cvar
/// generation gating (zero string lookups on normal frames).
pub fn sync_bot_debug_cvars_system(
    cvars: Option<Res<CvarStore>>,
    mut state: ResMut<BotDebugState>,
    mut last_gen: Local<Option<u64>>,
    mut last_raw: Local<Option<String>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    let current_gen = cvars.0.generation();
    if *last_gen == Some(current_gen) {
        return;
    }
    *last_gen = Some(current_gen);

    if let Some(raw) = cvars.0.get_str(CVAR_BOT_DEBUG)
        && last_raw.as_deref() != Some(raw)
    {
        *last_raw = Some(raw.to_owned());
        let (enabled, layers) = parse_bot_debug_cvar(raw);
        if state.enabled != enabled || state.layers != layers {
            state.enabled = enabled;
            state.layers = layers;
            if enabled {
                state.show_inspector_hud = true;
            } else {
                state.clear_snapshot();
            }
            state.dirty_subscription = true;
        }
    }

    if let Some(radius) = cvars.0.get_f32(CVAR_BOT_DEBUG_RADIUS) {
        let clamped = sanitize_radius(radius);
        if (state.inspect_radius - clamped).abs() > 0.5 {
            state.inspect_radius = clamped;
            if state.enabled {
                state.dirty_subscription = true;
            }
        }
    }
}

/// Result of handling one `bot` or `debugbot` local console command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotDebugCommandOutcome {
    /// Handled locally; optional console status text to print and optional server command to forward.
    Handled {
        console_line: Option<String>,
        forward_to_server: Option<String>,
    },
    /// Command does not belong to bot debug (`argv(0)` was neither `bot` nor `debugbot`).
    Ignored,
}

/// Pure helper executing a `bot ...` or `debugbot ...` command against [`BotDebugState`].
pub fn execute_bot_debug_command(
    args: &CmdArgs,
    state: &mut BotDebugState,
) -> BotDebugCommandOutcome {
    let head = args.argv(0).to_ascii_lowercase();
    if head != "bot" && head != "debugbot" {
        return BotDebugCommandOutcome::Ignored;
    }

    let tokens: Vec<&str> = (0..args.argc()).map(|i| args.argv(i)).collect();
    let parse_slice = if head == "debugbot" {
        tokens.as_slice()
    } else {
        tokens.get(1..).unwrap_or(&[])
    };

    if let Some(toggle) = parse_bot_draw_command(parse_slice) {
        state.apply_draw_toggle(toggle);
        let summary = if state.enabled {
            format!(
                "^3[botdebug]^7 layers={} radius={:.0} bot={}",
                state.layers.format_names(),
                state.inspect_radius,
                state
                    .selected_bot
                    .map_or_else(|| "auto".to_owned(), |s| s.to_string())
            )
        } else {
            "^3[botdebug]^7 overlay disabled".to_owned()
        };
        return BotDebugCommandOutcome::Handled {
            console_line: Some(summary),
            forward_to_server: None,
        };
    }

    // Support interactive goal/route authoring shortcuts via `bot addgoal|addroute|linkroute|togglegoal|goalprio`.
    if head == "bot"
        && let Some(sub) = parse_slice.first().map(|s| s.to_ascii_lowercase())
    {
        let action = match sub.as_str() {
            "addgoal" if parse_slice.len() >= 3 => Some(BotGoalAuthorAction::AddGoal {
                kind: parse_slice[1].to_owned(),
                name: parse_slice[2].to_owned(),
                radius: parse_slice
                    .get(3)
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(64.0),
            }),
            "togglegoal" if parse_slice.len() >= 3 => Some(BotGoalAuthorAction::ToggleGoal {
                name: parse_slice[1].to_owned(),
                enable: matches!(
                    parse_slice[2].to_ascii_lowercase().as_str(),
                    "1" | "on" | "true"
                ),
            }),
            "goalprio" if parse_slice.len() >= 3 => {
                parse_slice[2].parse::<f32>().ok().map(|priority| {
                    BotGoalAuthorAction::SetPriority {
                        name: parse_slice[1].to_owned(),
                        priority,
                    }
                })
            }
            "addroute" if parse_slice.len() >= 2 => Some(BotGoalAuthorAction::AddRouteNode {
                name: parse_slice[1].to_owned(),
            }),
            "linkroute" if parse_slice.len() >= 3 => Some(BotGoalAuthorAction::LinkRoute {
                from: parse_slice[1].to_owned(),
                to: parse_slice[2].to_owned(),
                weight: parse_slice
                    .get(3)
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(1.0),
            }),
            _ => None,
        };
        if let Some(author_action) = action {
            let wire = BotDebugClientRequest::AuthorGoal(author_action).format_client_command();
            return BotDebugCommandOutcome::Handled {
                console_line: Some(format!("^3[botdebug]^7 -> {wire}")),
                forward_to_server: Some(wire),
            };
        }

        // Unknown `bot ...` subcommands (e.g. `bot status` / `bot addbot`) forward verbatim to server.
        let rest = args.args_from(0);
        return BotDebugCommandOutcome::Handled {
            console_line: None,
            forward_to_server: Some(rest),
        };
    }

    BotDebugCommandOutcome::Handled {
        console_line: Some(
            "^3Usage:^7 bot draw_nav|draw_goals|draw_routes|draw_paths|draw_gates|draw_all|\
             draw_off | debugbot <slot|nearest|off>"
                .to_owned(),
        ),
        forward_to_server: None,
    }
}

/// Bevy system dispatching `bot ...` and `debugbot ...` [`LocalCommandEvent`]s.
pub fn handle_bot_debug_commands_system(
    mut events: MessageReader<LocalCommandEvent>,
    mut state: ResMut<BotDebugState>,
    mut cvars: Option<ResMut<CvarStore>>,
    mut print: MessageWriter<ConsolePrintEvent>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    for LocalCommandEvent(args) in events.read() {
        let prev_enabled = state.enabled;
        let prev_layers = state.layers;
        match execute_bot_debug_command(args, &mut state) {
            BotDebugCommandOutcome::Ignored => {}
            BotDebugCommandOutcome::Handled {
                console_line,
                forward_to_server,
            } => {
                if let Some(line) = console_line {
                    print.write(ConsolePrintEvent(line));
                }
                if let Some(cmd) = forward_to_server {
                    forward.write(ForwardToServerCommand(cmd));
                }
                if (state.enabled != prev_enabled || state.layers != prev_layers)
                    && let Some(cvars) = cvars.as_deref_mut()
                {
                    let val = if state.enabled {
                        state.layers.format_names()
                    } else {
                        "0".to_owned()
                    };
                    let _ = cvars.0.set(CVAR_BOT_DEBUG, &val);
                }
            }
        }
    }
}

/// Ingest incoming `bdbg ...` reliable server commands into [`BotDebugState`].
///
/// Fast-path skips non-`bdbg` server commands via a 5-byte prefix check.
pub fn ingest_bot_debug_server_commands_system(
    mut commands: MessageReader<UiServerCommand>,
    mut state: ResMut<BotDebugState>,
) {
    for UiServerCommand(cmd) in commands.read() {
        if !cmd.starts_with(BOT_DEBUG_SERVER_CMD)
            || cmd.as_bytes().get(BOT_DEBUG_SERVER_CMD.len()) != Some(&b' ')
        {
            continue;
        }
        match state.assembler.ingest_server_command(cmd) {
            Ok(Some(snapshot)) => {
                state.last_rx_seq = snapshot.seq;
                state.rx_snapshots = state.rx_snapshots.saturating_add(1);
                state.snapshot = Some(snapshot);
            }
            Ok(None) => {}
            Err(err) => {
                state.rx_errors = state.rx_errors.saturating_add(1);
                tracing::debug!(%err, "dropped malformed bdbg server command chunk");
            }
        }
    }
}

/// Forward subscription updates (`botdebug sub ...`) to the server whenever local debug toggles
/// change while connected, and clear stale snapshots upon disconnect.
pub fn sync_bot_debug_subscription_system(
    session: Option<Res<ClientGameSession>>,
    mut state: ResMut<BotDebugState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut was_connected: Local<bool>,
) {
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    if !connected {
        if *was_connected {
            state.clear_snapshot();
            *was_connected = false;
        }
        return;
    }
    if !*was_connected {
        *was_connected = true;
        if state.enabled && !state.layers.is_empty() {
            state.dirty_subscription = true;
        }
    }
    if !state.dirty_subscription {
        return;
    }
    state.dirty_subscription = false;
    let req = BotDebugClientRequest::SetSubscription {
        layers: state.effective_server_layers(),
        selected_bot: state.selected_bot,
        radius: state.inspect_radius,
    };
    forward.write(ForwardToServerCommand(req.format_client_command()));
}

/// Render the `bevy_egui` bot debug & authoring inspector HUD panel.
///
/// Strictly zero-overhead when disabled: gated by [`crate::ui::any_egui_overlay_visible`] and
/// immediately returns when [`BotDebugState::is_hud_visible`] is `false`.
pub fn render_bot_debug_inspector_system(
    mut contexts: EguiContexts,
    screen: Option<Res<State<UiScreen>>>,
    mut state: ResMut<BotDebugState>,
    mut draft: ResMut<BotDebugAuthorDraft>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    if !state.is_hud_visible() {
        return;
    }
    if screen
        .as_deref()
        .is_some_and(|s| *s.get() != UiScreen::InGame)
    {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    egui::Window::new("BOT DEBUG INSPECTOR")
        .id(egui::Id::new("etgold_bot_debug_inspector"))
        .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, 48.0))
        .resizable(true)
        .collapsible(true)
        .default_width(370.0)
        .frame(et_ingame_frame())
        .show(ctx, |ui| {
            render_layer_controls(ui, &mut state);
            ui.add_space(4.0);
            render_snapshot_stats(ui, &state);
            ui.add_space(4.0);
            render_bot_telemetry_table(ui, &mut state);
            ui.add_space(4.0);
            render_authoring_drawer(ui, &state, &mut draft, &mut forward);
        });
}

fn render_layer_controls(ui: &mut egui::Ui, state: &mut BotDebugState) {
    et_section_label(ui, "OVERLAY LAYERS");
    let toggles: [(&str, BotDebugLayers); 8] = [
        ("Nav", BotDebugLayers::NAV),
        ("Gates", BotDebugLayers::GATES),
        ("OffMesh", BotDebugLayers::OFFMESH),
        ("Routes", BotDebugLayers::ROUTES),
        ("Goals", BotDebugLayers::GOALS),
        ("Paths", BotDebugLayers::PATHS),
        ("LOS", BotDebugLayers::LOS),
        ("Brain", BotDebugLayers::BRAIN),
    ];
    ui.horizontal_wrapped(|ui| {
        for (label, layer) in toggles {
            let active = state.layers.contains(layer);
            if et_filter_chip(ui, label, active).clicked() {
                state.layers.toggle(layer);
                state.dirty_subscription = true;
            }
        }
    });

    ui.horizontal(|ui| {
        if et_button(ui, "All", egui::vec2(44.0, 22.0)).clicked() {
            state.layers = BotDebugLayers::ALL;
            state.dirty_subscription = true;
        }
        if et_button(ui, "Off", egui::vec2(44.0, 22.0)).clicked() {
            state.enabled = false;
            state.layers = BotDebugLayers::NONE;
            state.clear_snapshot();
            state.dirty_subscription = true;
        }
        ui.label(
            egui::RichText::new("Radius:")
                .small()
                .color(egui_colors::TEXT_MUTED),
        );
        let prev_r = state.inspect_radius;
        ui.add(
            egui::Slider::new(
                &mut state.inspect_radius,
                MIN_DEBUG_INSPECT_RADIUS..=MAX_DEBUG_INSPECT_RADIUS,
            )
            .step_by(64.0)
            .suffix("u"),
        );
        if (state.inspect_radius - prev_r).abs() > 1.0 {
            state.inspect_radius = sanitize_radius(state.inspect_radius);
            state.dirty_subscription = true;
        }
    });
}

fn render_snapshot_stats(ui: &mut egui::Ui, state: &BotDebugState) {
    let Some(snap) = state.snapshot.as_ref() else {
        ui.label(
            egui::RichText::new(
                "Awaiting server bdbg stream (requires ETGold server + sv_cheats 1 or admin).",
            )
            .small()
            .color(egui_colors::TEXT_MUTED),
        );
        return;
    };
    let trunc_tag = if snap.truncated { " [CAPPED]" } else { "" };
    let line = format!(
        "seq #{} | navgen {} | polys:{} gates:{} links:{} routes:{} goals:{} bots:{}{trunc_tag}",
        snap.seq,
        snap.nav_generation,
        snap.nav_polys.len(),
        snap.gates.len(),
        snap.offmesh_links.len(),
        snap.route_edges.len(),
        snap.goals.len(),
        snap.bots.len(),
    );
    ui.label(
        egui::RichText::new(line)
            .monospace()
            .small()
            .color(egui_colors::TEXT_PARCHMENT),
    );
}

fn render_bot_telemetry_table(ui: &mut egui::Ui, state: &mut BotDebugState) {
    et_section_label(ui, "DEBUGBOT TELEMETRY");
    let Some(snap) = state.snapshot.as_ref() else {
        return;
    };
    if snap.bots.is_empty() {
        ui.label(
            egui::RichText::new("No active native bots in snapshot.")
                .small()
                .color(egui_colors::TEXT_MUTED),
        );
        return;
    }

    let mut newly_selected: Option<u16> = None;
    let current_selected = state.selected_bot.or(snap.selected_bot);
    let bots_snapshot = snap.bots.clone();
    let los_total = snap.los_rays.len();
    let los_clear = snap.los_rays.iter().filter(|r| r.clear).count();
    let path_len = snap.selected_path.len();

    egui::ScrollArea::vertical()
        .id_salt("bot_debug_telemetry_scroll")
        .max_height(155.0)
        .show(ui, |ui| {
            egui::Grid::new("bot_debug_telemetry_grid")
                .striped(true)
                .spacing(egui::vec2(6.0, 2.0))
                .show(ui, |ui| {
                    for hdr in ["#", "Bot", "Team", "Cls", "HP", "Job", "WP"] {
                        ui.label(
                            egui::RichText::new(hdr)
                                .strong()
                                .small()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                    ui.end_row();

                    for bot in &bots_snapshot {
                        let is_sel = current_selected == Some(bot.slot);
                        let slot_txt = format!("{}", bot.slot);
                        if ui.selectable_label(is_sel, slot_txt).clicked() {
                            newly_selected = Some(bot.slot);
                        }
                        if ui.selectable_label(is_sel, &bot.name).clicked() {
                            newly_selected = Some(bot.slot);
                        }
                        let (team_txt, team_col) = match bot.team {
                            1 => ("AX", egui_colors::ACCENT_CRIMSON),
                            2 => ("AL", egui_colors::ACCENT_ALLIES),
                            _ => ("SP", egui_colors::TEXT_MUTED),
                        };
                        ui.label(egui::RichText::new(team_txt).small().color(team_col));
                        ui.label(
                            egui::RichText::new(bot_class_short(bot.class))
                                .monospace()
                                .small(),
                        );
                        let hp_col = if bot.vital != DebugBotVital::Alive {
                            egui_colors::ACCENT_URGENT
                        } else {
                            egui_colors::TEXT_PARCHMENT
                        };
                        ui.label(
                            egui::RichText::new(format!("{}", bot.health))
                                .monospace()
                                .small()
                                .color(hp_col),
                        );
                        ui.label(
                            egui::RichText::new(&bot.job)
                                .small()
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                        let wp_txt = if bot.path_partial {
                            format!("{}*", bot.path_waypoints)
                        } else {
                            format!("{}", bot.path_waypoints)
                        };
                        ui.label(egui::RichText::new(wp_txt).monospace().small());
                        ui.end_row();
                    }
                });
        });

    if let Some(slot) = newly_selected
        && state.selected_bot != Some(slot)
    {
        state.selected_bot = Some(slot);
        state.layers |= BotDebugLayers::PATHS | BotDebugLayers::LOS | BotDebugLayers::BRAIN;
        state.dirty_subscription = true;
    }

    if let Some(sel) = bots_snapshot
        .iter()
        .find(|b| current_selected == Some(b.slot))
    {
        render_selected_bot_card(ui, sel, path_len, los_clear, los_total);
    }
}

fn render_selected_bot_card(
    ui: &mut egui::Ui,
    bot: &DebugBotSummary,
    path_len: usize,
    los_clear: usize,
    los_total: usize,
) {
    ui.separator();
    let goal_str = bot.goal_pos.map_or_else(
        || "-".to_owned(),
        |g| format!("({:.0},{:.0},{:.0})", g.x, g.y, g.z),
    );
    let steer_str = bot.steer_target.map_or_else(
        || "-".to_owned(),
        |s| format!("({:.0},{:.0},{:.0})", s.x, s.y, s.z),
    );
    ui.label(
        egui::RichText::new(format!(
            "Selected #{}: {} | {} | stall={}ms | targets={} | LOS={los_clear}/{los_total}",
            bot.slot,
            bot.name,
            bot.vital.label(),
            bot.stalled_ms,
            bot.perceived_targets,
        ))
        .small()
        .color(egui_colors::ACCENT_GOLD),
    );
    ui.label(
        egui::RichText::new(format!(
            "pos=({:.0},{:.0},{:.0}) goal={goal_str} steer={steer_str} path={path_len}wp",
            bot.origin.x, bot.origin.y, bot.origin.z,
        ))
        .monospace()
        .small()
        .color(egui_colors::TEXT_MUTED),
    );
}

fn render_authoring_drawer(
    ui: &mut egui::Ui,
    state: &BotDebugState,
    draft: &mut BotDebugAuthorDraft,
    forward: &mut MessageWriter<ForwardToServerCommand>,
) {
    ui.separator();
    ui.horizontal(|ui| {
        if et_filter_chip(ui, "Goal / Route Authoring", draft.show_authoring).clicked() {
            draft.show_authoring = !draft.show_authoring;
        }
        if let Some(nearest) = state.snapshot.as_ref().and_then(|s| s.goals.first()) {
            let next_enable = !nearest.active;
            let btn_label = if nearest.active {
                "Disable Nearest"
            } else {
                "Enable Nearest"
            };
            if et_button(ui, btn_label, egui::vec2(116.0, 22.0)).clicked() {
                let cmd = BotDebugClientRequest::AuthorGoal(BotGoalAuthorAction::ToggleGoal {
                    name: nearest.name.clone(),
                    enable: next_enable,
                })
                .format_client_command();
                forward.write(ForwardToServerCommand(cmd));
            }
        }
    });

    if !draft.show_authoring {
        return;
    }

    ui.add_space(3.0);
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("bot_debug_author_kind")
            .width(96.0)
            .selected_text(&draft.goal_kind)
            .show_ui(ui, |ui| {
                for &kind in AUTHOR_GOAL_KINDS {
                    ui.selectable_value(&mut draft.goal_kind, kind.to_owned(), kind);
                }
            });
        ui.add(
            egui::TextEdit::singleline(&mut draft.goal_name)
                .desired_width(132.0)
                .hint_text("Goal name"),
        );
        if et_primary_button(ui, "+ Place Goal", egui::vec2(96.0, 22.0)).clicked() {
            let cmd = BotDebugClientRequest::AuthorGoal(BotGoalAuthorAction::AddGoal {
                kind: draft.goal_kind.clone(),
                name: draft.goal_name.clone(),
                radius: draft.goal_radius,
            })
            .format_client_command();
            forward.write(ForwardToServerCommand(cmd));
        }
    });

    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("Goal radius:")
                .small()
                .color(egui_colors::TEXT_MUTED),
        );
        ui.add(
            egui::Slider::new(&mut draft.goal_radius, 16.0..=256.0)
                .step_by(8.0)
                .suffix("u"),
        );
    });

    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut draft.route_name)
                .desired_width(132.0)
                .hint_text("ROUTE_name"),
        );
        if et_button(ui, "+ Route Node", egui::vec2(102.0, 22.0)).clicked() {
            let cmd = BotDebugClientRequest::AuthorGoal(BotGoalAuthorAction::AddRouteNode {
                name: draft.route_name.clone(),
            })
            .format_client_command();
            forward.write(ForwardToServerCommand(cmd));
        }
        if et_button(ui, "Link ->", egui::vec2(64.0, 22.0)).clicked() {
            let cmd = BotDebugClientRequest::AuthorGoal(BotGoalAuthorAction::LinkRoute {
                from: draft.link_from.clone(),
                to: draft.route_name.clone(),
                weight: draft.link_weight,
            })
            .format_client_command();
            forward.write(ForwardToServerCommand(cmd));
        }
    });
}

const fn bot_class_short(class: u8) -> &'static str {
    match class {
        0 => "SOL",
        1 => "MED",
        2 => "ENG",
        3 => "FOP",
        4 => "COV",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::bot_debug::{BotDebugSnapshot, encode_server_commands};

    use super::*;

    #[test]
    fn cvar_registration_and_parsing_cover_off_default_and_layer_masks() {
        let mut cvars = CvarRegistry::new();
        register_bot_debug_cvars(&mut cvars);
        assert_eq!(cvars.get_str(CVAR_BOT_DEBUG), Some("0"));

        assert_eq!(parse_bot_debug_cvar("0"), (false, BotDebugLayers::NONE));
        assert_eq!(parse_bot_debug_cvar("off"), (false, BotDebugLayers::NONE));

        let (on_default, default_layers) = parse_bot_debug_cvar("1");
        assert!(on_default);
        assert!(default_layers.contains(BotDebugLayers::NAV));
        assert!(default_layers.contains(BotDebugLayers::GOALS));
        assert!(default_layers.contains(BotDebugLayers::PATHS));

        let (on_custom, custom_layers) = parse_bot_debug_cvar("routes|gates");
        assert!(on_custom);
        assert_eq!(
            custom_layers,
            BotDebugLayers::ROUTES | BotDebugLayers::GATES
        );
    }

    #[test]
    fn bot_and_debugbot_console_commands_toggle_layers_and_forward_server_subcommands() {
        let mut state = BotDebugState::default();

        let res = execute_bot_debug_command(&CmdArgs::tokenize("bot draw_nav 1"), &mut state);
        assert!(matches!(
            res,
            BotDebugCommandOutcome::Handled {
                console_line: Some(_),
                forward_to_server: None
            }
        ));
        assert!(state.enabled);
        assert!(state.layers.contains(BotDebugLayers::NAV));
        assert!(state.dirty_subscription);

        let _ = execute_bot_debug_command(&CmdArgs::tokenize("bot draw_goals 1"), &mut state);
        assert!(state.layers.contains(BotDebugLayers::GOALS));

        let _ = execute_bot_debug_command(&CmdArgs::tokenize("debugbot 5"), &mut state);
        assert_eq!(state.selected_bot, Some(5));
        assert!(state.layers.contains(BotDebugLayers::PATHS));
        assert!(state.layers.contains(BotDebugLayers::LOS));
        assert!(state.layers.contains(BotDebugLayers::BRAIN));

        // Authoring shortcut builds a `botdebug author ...` command to forward.
        let author = execute_bot_debug_command(
            &CmdArgs::tokenize("bot addgoal defend DEFEND_bridge 96"),
            &mut state,
        );
        assert_eq!(
            author,
            BotDebugCommandOutcome::Handled {
                console_line: Some(
                    "^3[botdebug]^7 -> botdebug author addgoal defend DEFEND_bridge 96".to_owned()
                ),
                forward_to_server: Some(
                    "botdebug author addgoal defend DEFEND_bridge 96".to_owned()
                ),
            }
        );

        // Non-draw server bot subcommand forwards verbatim.
        let srv = execute_bot_debug_command(&CmdArgs::tokenize("bot status"), &mut state);
        assert_eq!(
            srv,
            BotDebugCommandOutcome::Handled {
                console_line: None,
                forward_to_server: Some("bot status".to_owned()),
            }
        );

        // Turning off clears snapshot and disables rendering.
        let _ = execute_bot_debug_command(&CmdArgs::tokenize("bot draw_off"), &mut state);
        assert!(!state.enabled);
        assert!(!state.is_hud_visible());
    }

    #[test]
    fn server_command_ingestion_system_decodes_bdbg_and_ignores_unrelated_commands() {
        let mut app = App::new();
        app.init_resource::<BotDebugState>()
            .add_message::<UiServerCommand>()
            .add_systems(Update, ingest_bot_debug_server_commands_system);

        let snap = BotDebugSnapshot {
            seq: 9,
            server_time_ms: 4_200,
            active_layers: BotDebugLayers::NAV | BotDebugLayers::GOALS,
            ..BotDebugSnapshot::default()
        };
        let chunks = encode_server_commands(&snap).expect("encode chunks");
        {
            let mut writer = app.world_mut().resource_mut::<Messages<UiServerCommand>>();
            writer.write(UiServerCommand("print \"ignored\"".to_owned()));
            for c in chunks {
                writer.write(UiServerCommand(c));
            }
        }
        app.update();

        let state = app.world().resource::<BotDebugState>();
        assert_eq!(state.rx_snapshots, 1);
        assert_eq!(state.rx_errors, 0);
        assert_eq!(state.last_rx_seq, 9);
        assert_eq!(
            state.snapshot.as_ref().map(|s| s.server_time_ms),
            Some(4_200)
        );
    }
}
