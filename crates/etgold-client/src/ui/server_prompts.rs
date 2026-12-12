//! Server-requested prompts from the cgame (`CGameOutput.prompts`): the teamkill
//! complaint question (`complaint <client>`), its result banner (`complaint <code>`) and the
//! tap-out request (`reqforcespawn`, `UIMENU_WM_TAPOUT[_LMS]`).

use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::CGamePrompt;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::ForwardToServerCommand;
use crate::i18n::{tr, tr_fmt};
use crate::input::{InputKey, KeyBindTable};
use crate::ui::state::{CvarStore, HudViewModel, UiScreen};
use crate::ui::theme::{
    egui_colors, et_cancel_button, et_compact_titlebar, et_ingame_frame, et_primary_button,
};
use crate::ui::virtual_screen::{HAnchor, VAnchor, VRect, VirtualScreen};

/// How long a complaint result banner stays up (seconds).
const STATUS_SECS: f64 = 5.0;

/// The prompt currently shown, if any.
#[derive(Debug, Clone, PartialEq)]
pub enum ActivePrompt {
    /// File a teamkill complaint against `name` (`vote yes` / `vote no`).
    Complaint {
        /// Offending player's display name.
        name: String,
        /// Server time (ms) when the prompt lapses.
        expires_at_ms: i32,
    },
    /// Result text for a filed / rejected complaint.
    Status {
        /// Banner text.
        message: String,
        /// Real time (s) when the banner hides.
        until_secs: f64,
    },
    /// Tap out now (`forcetapout`) or keep waiting for a medic.
    TapOut {
        /// Last Man Standing wording.
        last_man_standing: bool,
    },
}

/// Server prompt state.
#[derive(Resource, Debug, Default)]
pub struct ServerPromptState {
    /// Prompt on screen.
    pub active: Option<ActivePrompt>,
}

impl ServerPromptState {
    /// Applies one cgame prompt; `name_of` resolves a client number to a display name.
    pub fn apply(&mut self, prompt: &CGamePrompt, now_secs: f64, name_of: impl Fn(i32) -> String) {
        self.active = Some(match prompt {
            CGamePrompt::Complaint {
                client_num,
                expires_at_ms,
            } => ActivePrompt::Complaint {
                name: name_of(*client_num),
                expires_at_ms: *expires_at_ms,
            },
            CGamePrompt::ComplaintStatus { message, .. } => ActivePrompt::Status {
                message: message.clone(),
                until_secs: now_secs + STATUS_SECS,
            },
            CGamePrompt::TapOut { last_man_standing } => ActivePrompt::TapOut {
                last_man_standing: *last_man_standing,
            },
        });
    }

    /// Whether the prompt is a mouse-interactive modal that releases the cursor (the tap-out
    /// popup, `UIMENU_WM_TAPOUT[_LMS]`). The complaint question stays keyboard-only, answered
    /// with the vote keys like `CG_DrawVote`.
    #[must_use]
    pub fn is_modal(&self) -> bool {
        matches!(self.active, Some(ActivePrompt::TapOut { .. }))
    }

    /// Drops prompts that have lapsed.
    pub fn expire(&mut self, now_secs: f64, server_time_ms: i32) {
        let lapsed = match &self.active {
            Some(ActivePrompt::Complaint { expires_at_ms, .. }) => server_time_ms > *expires_at_ms,
            Some(ActivePrompt::Status { until_secs, .. }) => now_secs > *until_secs,
            _ => false,
        };
        if lapsed {
            self.active = None;
        }
    }
}

/// Text and server command for an answered prompt.
#[must_use]
pub fn answer_command(prompt: &ActivePrompt, yes: bool) -> Option<&'static str> {
    match prompt {
        ActivePrompt::Complaint { .. } => Some(if yes { "vote yes" } else { "vote no" }),
        ActivePrompt::TapOut { .. } => yes.then_some("forcetapout"),
        ActivePrompt::Status { .. } => None,
    }
}

/// Collects prompts from the current frame's cgame output.
pub fn collect_server_prompts_system(
    time: Res<Time<Real>>,
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    mut state: ResMut<ServerPromptState>,
) {
    let now = time.elapsed_secs_f64();
    if !frame.active {
        state.active = None;
        return;
    }
    let cg = &session.cgame.state;
    for prompt in &frame.output.prompts {
        state.apply(prompt, now, |n| {
            cg.players
                .get(&n)
                .map_or_else(|| format!("client {n}"), |p| p.name.clone())
        });
    }
    state.expire(now, frame.cg_time_ms);
}

/// Virtual-screen anchor rectangle for server prompts (`640x480` virtual space).
pub const SERVER_PROMPT_RECT: VRect = VRect::new(160.0, 96.0, 320.0, 72.0);

/// Computes the top screen-space Y offset for server prompts via [`VirtualScreen`] instead of a
/// hardcoded pixel value.
#[must_use]
pub fn server_prompt_top_offset(vs: &VirtualScreen) -> f32 {
    vs.to_screen(SERVER_PROMPT_RECT, HAnchor::Center, VAnchor::Top)
        .y
}

/// Key bound to `command` (`Binding_ForCommand`-style hint), or `fallback`.
fn bound_key_name(
    binds: Option<&KeyBindTable>,
    command: &str,
    fallback: &'static str,
) -> &'static str {
    binds
        .and_then(|b| b.key_for_command(command))
        .map_or(fallback, InputKey::to_quake_name)
}

/// Draws the active prompt. The tap-out popup is a modal with clickable YES / NO buttons (the
/// cursor is released for it; `F1` / `Enter` answer yes and `F2` / `Esc` no); the complaint
/// question is answered through the pause menu or vote keys (`vote yes` / `vote no`).
#[allow(clippy::too_many_arguments)] // Bevy injects each system parameter separately.
pub fn render_server_prompts_system(
    mut contexts: EguiContexts,
    hints: crate::ui::controller_nav::PadHints,
    screen: Res<State<UiScreen>>,
    cvars: Option<Res<CvarStore>>,
    hud: Option<Res<HudViewModel>>,
    binds: Option<Res<KeyBindTable>>,
    mut state: ResMut<ServerPromptState>,
    mut forward: MessageWriter<ForwardToServerCommand>,
) {
    if *screen.get() != UiScreen::InGame {
        return;
    }
    let Some(prompt) = state.active.clone() else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let content = ctx.content_rect();
    let hud_scale = cvars
        .as_deref()
        .and_then(|c| c.0.get_f32("cg_hudScale"))
        .filter(|s| s.is_finite() && *s > 0.0 && (*s - 1.0).abs() > f32::EPSILON)
        .or_else(|| {
            hud.as_deref()
                .map(|h| h.hud_scale)
                .filter(|s| s.is_finite() && *s > 0.0)
        })
        .unwrap_or(1.0);
    let vs = VirtualScreen::new(content.width(), content.height(), hud_scale);
    let top_offset = server_prompt_top_offset(&vs);

    let (title, body) = match &prompt {
        ActivePrompt::Complaint { name, .. } => (
            tr("TEAMKILL"),
            tr_fmt("File complaint against %s^7 for team-killing?", &[name]),
        ),
        ActivePrompt::Status { message, .. } => (tr("COMPLAINT"), message.clone()),
        ActivePrompt::TapOut { last_man_standing } => (
            tr("TAP OUT"),
            if *last_man_standing {
                tr("Tap out and spectate until the next round?")
            } else {
                tr("Tap out to the next reinforcement wave?")
            },
        ),
    };
    let tap_out = matches!(prompt, ActivePrompt::TapOut { .. });
    let mut answer = None;
    if tap_out {
        ctx.input(|i| {
            if i.key_pressed(egui::Key::F1) || i.key_pressed(egui::Key::Enter) {
                answer = Some(true);
            } else if i.key_pressed(egui::Key::F2) || i.key_pressed(egui::Key::Escape) {
                answer = Some(false);
            }
        });
    }
    let style = hints.style();
    let (yes_key, no_key) = (
        bound_key_name(binds.as_deref(), "vote yes", "F1"),
        bound_key_name(binds.as_deref(), "vote no", "F2"),
    );
    egui::Window::new(&title)
        .id(egui::Id::new("etgold_server_prompt"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, top_offset))
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            et_compact_titlebar(ui, &title, |_| {});
            ui.add_space(6.0);
            ui.label(crate::ui::theme::quake_colored_layout_job(
                &body,
                egui::FontId::proportional(14.0),
                egui_colors::ACCENT_GOLD,
            ));
            if tap_out {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let yes = if style.is_some() {
                        tr("YES")
                    } else {
                        tr("YES (F1)")
                    };
                    let no = if style.is_some() {
                        tr("NO")
                    } else {
                        tr("NO (F2)")
                    };
                    if et_primary_button(ui, &yes, egui::vec2(88.0, 22.0)).clicked() {
                        answer = Some(true);
                    }
                    if et_cancel_button(ui, &no, egui::vec2(88.0, 22.0)).clicked() {
                        answer = Some(false);
                    }
                });
            } else if matches!(prompt, ActivePrompt::Complaint { .. }) {
                ui.add_space(4.0);
                if let Some(style) = style {
                    crate::ui::input_hints::render_input_hint(
                        ui,
                        style.short_label(crate::input::PadKey::Start),
                        &tr("VOTE"),
                        12.0,
                    );
                    return;
                }
                let yes_lbl = tr("Yes");
                let no_lbl = tr("No");
                crate::ui::input_hints::render_input_hint_row(
                    ui,
                    &[(yes_key, yes_lbl.as_str()), (no_key, no_lbl.as_str())],
                    12.0,
                );
            }
        });
    if let Some(yes) = answer {
        if let Some(cmd) = answer_command(&prompt, yes) {
            forward.write(ForwardToServerCommand(cmd.to_owned()));
        }
        state.active = None;
    }
}

/// Clears an open prompt once the player answers with the vote keys (`vote yes/no`); a
/// `vote yes` answering the tap-out question also sends `forcetapout`.
pub fn clear_prompt_on_vote_system(
    mut forwarded: ResMut<Messages<ForwardToServerCommand>>,
    mut cursor: Local<MessageCursor<ForwardToServerCommand>>,
    mut state: ResMut<ServerPromptState>,
) {
    let mut tap_out = false;
    for ForwardToServerCommand(text) in cursor.read(&forwarded) {
        let lower = text.trim().to_ascii_lowercase();
        let Some(choice) = lower.strip_prefix("vote ").map(str::trim) else {
            if lower == "forcetapout" {
                state.active = None;
            }
            continue;
        };
        if matches!(state.active, Some(ActivePrompt::TapOut { .. }))
            && matches!(choice, "yes" | "y" | "1")
        {
            tap_out = true;
        }
        state.active = None;
    }
    if tap_out {
        forwarded.write(ForwardToServerCommand("forcetapout".to_owned()));
    }
}

/// Plugin for cgame server prompts.
pub struct ServerPromptsPlugin;

impl Plugin for ServerPromptsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ServerPromptState>()
            .add_systems(
                Update,
                (collect_server_prompts_system, clear_prompt_on_vote_system),
            )
            .add_systems(EguiPrimaryContextPass, render_server_prompts_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complaint_prompt_resolves_name_and_expires_on_server_time() {
        let mut s = ServerPromptState::default();
        s.apply(
            &CGamePrompt::Complaint {
                client_num: 3,
                expires_at_ms: 1000,
            },
            0.0,
            |n| format!("p{n}"),
        );
        assert_eq!(
            s.active,
            Some(ActivePrompt::Complaint {
                name: "p3".into(),
                expires_at_ms: 1000
            })
        );
        s.expire(0.0, 999);
        assert!(s.active.is_some());
        s.expire(0.0, 1001);
        assert!(s.active.is_none());
    }

    #[test]
    fn status_banner_times_out_and_answers_map_to_commands() {
        let mut s = ServerPromptState::default();
        s.apply(
            &CGamePrompt::ComplaintStatus {
                code: -1,
                message: "Complaint filed".into(),
            },
            10.0,
            |_| String::new(),
        );
        s.expire(14.0, 0);
        assert!(s.active.is_some());
        s.expire(15.5, 0);
        assert!(s.active.is_none());

        let complaint = ActivePrompt::Complaint {
            name: String::new(),
            expires_at_ms: 0,
        };
        assert_eq!(answer_command(&complaint, true), Some("vote yes"));
        assert_eq!(answer_command(&complaint, false), Some("vote no"));
        let tap = ActivePrompt::TapOut {
            last_man_standing: false,
        };
        assert_eq!(answer_command(&tap, true), Some("forcetapout"));
        assert_eq!(answer_command(&tap, false), None);
    }

    fn prompt_app(prompt: ActivePrompt) -> App {
        let mut app = App::new();
        app.add_message::<ForwardToServerCommand>()
            .insert_resource(ServerPromptState {
                active: Some(prompt),
            })
            .add_systems(Update, clear_prompt_on_vote_system);
        app
    }

    fn sent(app: &App) -> Vec<String> {
        app.world()
            .resource::<Messages<ForwardToServerCommand>>()
            .iter_current_update_messages()
            .map(|m| m.0.clone())
            .collect()
    }

    #[test]
    fn vote_yes_answers_tap_out_with_forcetapout() {
        // F1 (`vote yes`) on `reqforcespawn` taps out.
        let mut app = prompt_app(ActivePrompt::TapOut {
            last_man_standing: false,
        });
        assert!(app.world().resource::<ServerPromptState>().is_modal());
        app.world_mut()
            .write_message(ForwardToServerCommand("vote yes".to_owned()));
        app.update();
        assert!(app.world().resource::<ServerPromptState>().active.is_none());
        assert!(sent(&app).contains(&"forcetapout".to_owned()));
        // The emitted `forcetapout` is not re-answered next frame.
        app.update();
        assert!(sent(&app).is_empty());

        // `vote no` just dismisses.
        let mut app = prompt_app(ActivePrompt::TapOut {
            last_man_standing: true,
        });
        app.world_mut()
            .write_message(ForwardToServerCommand("vote no".to_owned()));
        app.update();
        assert!(app.world().resource::<ServerPromptState>().active.is_none());
        assert!(!sent(&app).contains(&"forcetapout".to_owned()));

        // A complaint is keyboard-only (no cursor release) and never taps out.
        let mut app = prompt_app(ActivePrompt::Complaint {
            name: "x".into(),
            expires_at_ms: 10,
        });
        assert!(!app.world().resource::<ServerPromptState>().is_modal());
        app.world_mut()
            .write_message(ForwardToServerCommand("vote yes".to_owned()));
        app.update();
        assert!(app.world().resource::<ServerPromptState>().active.is_none());
        assert!(!sent(&app).contains(&"forcetapout".to_owned()));
    }

    #[test]
    fn complaint_hint_names_the_bound_vote_keys() {
        let mut binds = KeyBindTable::empty();
        binds.bind(InputKey::Key(KeyCode::KeyY), "vote yes");
        assert_eq!(bound_key_name(Some(&binds), "vote yes", "F1"), "Y");
        assert_eq!(bound_key_name(Some(&binds), "vote no", "F2"), "F2");
        assert_eq!(bound_key_name(None, "vote yes", "F1"), "F1");
    }

    #[test]
    fn server_prompt_offset_scales_with_virtual_screen() {
        let vs_4_3 = VirtualScreen::new(640.0, 480.0, 1.0);
        let vs_1080 = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let vs_scaled = VirtualScreen::new(1920.0, 1080.0, 1.25);
        assert!((server_prompt_top_offset(&vs_4_3) - 96.0).abs() < 1e-3);
        assert!((server_prompt_top_offset(&vs_1080) - 96.0 * 2.25).abs() < 1e-2);
        assert!((server_prompt_top_offset(&vs_scaled) - 96.0 * 2.25 * 1.25).abs() < 1e-2);
    }
}
