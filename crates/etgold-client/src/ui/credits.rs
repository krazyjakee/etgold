//! Credits and changelog screens plus the main-menu extras bar (#107), after ET:Legacy
//! `credits_*.menu`, `changelog.menu` and `options_system_language.menu`.
//!
//! The extras bar (bottom-left of the main menu) opens the credits, the changelog and the IRC
//! chat pane, and selects the UI language (`cl_lang`, applied live by [`crate::i18n`]).
//! Commands: `credits`, `changelog`.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::CmdArgs;

use crate::bridge::ClientGameSession;
use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::i18n::{self, tr};
use crate::irc::IrcClient;
use crate::ui::theme::egui_colors;
use crate::ui::{CvarStore, UiScreen};

/// Credits sections: `(heading msgid, lines)`.
pub const CREDITS: &[(&str, &[&str])] = &[
    ("Programming", &["The ETGold contributors"]),
    (
        "Based on",
        &[
            "Wolfenstein: Enemy Territory — Splash Damage / id Software / Activision",
            "Enemy Territory GPL source release — id Software (2010)",
            "ET: Legacy — the ET: Legacy team (reference implementation)",
            "Bevy, wgpu and egui — their respective contributors",
        ],
    ),
    (
        "Special thanks",
        &[
            "The Wolfenstein: Enemy Territory community",
            "Server admins and mappers keeping ET alive",
        ],
    ),
];

/// Built-in changelog: `(version, entries)`, newest first.
pub const CHANGELOG: &[(&str, &[&str])] = &[(
    "0.1.0",
    &[
        "Protocol 84 networking: OOB, netchan, Huffman, delta snapshots, server browser",
        "Layered PK3 VFS with sv_pure checks and HTTP/UDP autodownload",
        "IBSP v47 maps, Q3 shaders, hybrid lighting and visual presets",
        "Character models (.md3/.mdm/.mdx), bg_pmove physics and prediction",
        "GPU particles, dynamic combat lights, decals, weather and spatial audio",
        "HUD, limbo menu, scoreboard, console, settings and first-launch wizard",
        "Command buffer, configs, player profiles and screenshots",
        "Crash reports, versionInfo, opt-in update check",
        "IRC chat, credits / changelog screens, master MOTD and cl_lang localisation",
    ],
)];

/// Which extra screens are open.
#[derive(Resource, Debug, Default)]
pub struct CreditsUiState {
    /// Credits window.
    pub show_credits: bool,
    /// Changelog window.
    pub show_changelog: bool,
}

/// Credits, changelog and the main-menu extras bar.
pub struct CreditsUiPlugin;

impl Plugin for CreditsUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CreditsUiState>()
            .add_systems(Startup, register_credits_commands_system)
            .add_systems(Update, credits_command_system.after(CmdSystems::Execute))
            .add_systems(
                EguiPrimaryContextPass,
                (render_extras_bar_system, render_credits_windows_system).chain(),
            );
    }
}

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

fn register_credits_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry {
        registry.add("credits", "Shows the credits.", cmd_dispatch_local);
        registry.add("changelog", "Shows the changelog.", cmd_dispatch_local);
    }
}

fn credits_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut state: ResMut<CreditsUiState>,
) {
    for ev in local.read() {
        match ev.name().as_str() {
            "credits" => state.show_credits = !state.show_credits,
            "changelog" => state.show_changelog = !state.show_changelog,
            _ => {}
        }
    }
}

/// Bottom-left main-menu bar: credits, changelog, IRC chat and the language selector.
fn render_extras_bar_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut state: ResMut<CreditsUiState>,
    mut irc: Option<ResMut<IrcClient>>,
    mut cvars: ResMut<CvarStore>,
    session: Res<ClientGameSession>,
) {
    if *screen.get() != UiScreen::MainMenu {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let current = cvars
        .0
        .get_str("cl_lang")
        .unwrap_or(i18n::DEFAULT_LANGUAGE)
        .to_owned();
    let mut chosen: Option<String> = None;
    egui::Area::new(egui::Id::new("etgold_menu_extras"))
        .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -12.0))
        .show(ctx, |ui| {
            egui::Frame::window(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button(tr("CREDITS")).clicked() {
                        state.show_credits = !state.show_credits;
                    }
                    if ui.button(tr("CHANGELOG")).clicked() {
                        state.show_changelog = !state.show_changelog;
                    }
                    if let Some(irc) = irc.as_mut() {
                        let mut label = tr("IRC CHAT");
                        if irc.unread > 0 {
                            let unread = i18n::trn("%d new message", "%d new messages", irc.unread)
                                .replace("%d", &irc.unread.to_string());
                            label = format!("{label} ({unread})");
                        }
                        if ui.button(label).clicked() {
                            irc.show_pane = !irc.show_pane;
                            irc.unread = 0;
                        }
                    }
                    ui.separator();
                    ui.label(tr("Language"));
                    egui::ComboBox::from_id_salt("etgold_cl_lang")
                        .selected_text(i18n::language_name(&current))
                        .show_ui(ui, |ui| {
                            for code in i18n::available_languages(session.vfs.as_deref()) {
                                let selected = code.eq_ignore_ascii_case(&current);
                                if ui
                                    .selectable_label(selected, i18n::language_name(&code))
                                    .clicked()
                                    && !selected
                                {
                                    chosen = Some(code);
                                }
                            }
                        });
                });
            });
        });
    if let Some(code) = chosen {
        // `cl_lang` is applied on the next frame by `i18n::apply_language_system`.
        let _ = cvars.0.set("cl_lang", &code);
    }
}

fn render_credits_windows_system(mut contexts: EguiContexts, mut state: ResMut<CreditsUiState>) {
    if !state.show_credits && !state.show_changelog {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    if state.show_credits {
        let mut open = true;
        egui::Window::new(tr("CREDITS"))
            .id(egui::Id::new("etgold_credits"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new("ETGOLD")
                            .size(28.0)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(
                        egui::RichText::new(crate::crash::version_string())
                            .color(egui_colors::TEXT_MUTED),
                    );
                    for (heading, lines) in CREDITS {
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(tr(heading))
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        for line in *lines {
                            ui.label(*line);
                        }
                    }
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(
                            "Wolfenstein: Enemy Territory is a trademark of id Software. ETGold \
                             ships no game assets.",
                        )
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                    );
                });
            });
        state.show_credits = open;
    }
    if state.show_changelog {
        let mut open = true;
        egui::Window::new(tr("CHANGELOG"))
            .id(egui::Id::new("etgold_changelog"))
            .open(&mut open)
            .collapsible(false)
            .default_size([520.0, 360.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (version, entries) in CHANGELOG {
                        ui.label(
                            egui::RichText::new(format!("ETGold {version}"))
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        for entry in *entries {
                            ui.label(format!("• {entry}"));
                        }
                        ui.add_space(8.0);
                    }
                });
            });
        state.show_changelog = open;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_lists_this_version() {
        assert!(
            CHANGELOG
                .iter()
                .any(|(v, _)| *v == env!("CARGO_PKG_VERSION"))
        );
        assert!(CREDITS.iter().all(|(_, lines)| !lines.is_empty()));
    }
}
