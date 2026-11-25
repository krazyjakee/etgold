//! Server-requested prompts from the cgame (`CGameOutput.prompts`, #63): the teamkill
//! complaint question (`complaint <client>`), its result banner (`complaint <code>`) and the
//! tap-out request (`reqforcespawn`, `UIMENU_WM_TAPOUT[_LMS]`).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cgame::CGamePrompt;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::ForwardToServerCommand;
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

/// Draws the active prompt with accept/decline buttons (the vote keys also answer).
pub fn render_server_prompts_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    cvars: Option<Res<CvarStore>>,
    hud: Option<Res<HudViewModel>>,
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
            "TEAMKILL",
            format!("File complaint against {name}^7 for team-killing?"),
        ),
        ActivePrompt::Status { message, .. } => ("COMPLAINT", message.clone()),
        ActivePrompt::TapOut { last_man_standing } => (
            "TAP OUT",
            if *last_man_standing {
                "Tap out and spectate until the next round?".to_owned()
            } else {
                "Tap out to the next reinforcement wave?".to_owned()
            },
        ),
    };
    let mut answer = None;
    egui::Window::new(title)
        .id(egui::Id::new("etgold_server_prompt"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, top_offset))
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            et_compact_titlebar(ui, title, |_| {});
            ui.add_space(6.0);
            ui.label(crate::ui::theme::quake_colored_layout_job(
                &body,
                egui::FontId::proportional(14.0),
                egui_colors::ACCENT_GOLD,
            ));
            if !matches!(prompt, ActivePrompt::Status { .. }) {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if et_primary_button(ui, "YES (F1)", egui::vec2(88.0, 22.0)).clicked() {
                        answer = Some(true);
                    }
                    if et_cancel_button(ui, "NO (F2)", egui::vec2(88.0, 22.0)).clicked() {
                        answer = Some(false);
                    }
                });
            }
        });
    if let Some(yes) = answer {
        if let Some(cmd) = answer_command(&prompt, yes) {
            forward.write(ForwardToServerCommand(cmd.to_owned()));
        }
        state.active = None;
    }
}

/// Clears an open prompt once the player answers with the vote keys (`vote yes/no`).
pub fn clear_prompt_on_vote_system(
    mut forwarded: MessageReader<ForwardToServerCommand>,
    mut state: ResMut<ServerPromptState>,
) {
    for ForwardToServerCommand(text) in forwarded.read() {
        let lower = text.trim().to_ascii_lowercase();
        if lower.starts_with("vote ") || lower == "forcetapout" {
            state.active = None;
        }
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
