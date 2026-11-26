//! Update menus (#171): the main-menu update button, the update dialog (version details,
//! verified download progress, error / retry, restart or installer hand-off and the release page
//! fallback) and the Options "UPDATES" section.
//!
//! The session itself lives in [`crate::diagnostics::UpdateState`]. Everything here renders on
//! [`UiScreen::MainMenu`] only, so no update is ever prompted, downloaded or applied during a
//! match. The Options section ([`render_options_update_section`]) is drawn by the settings
//! window, which only holds the cvar registry, so it talks to [`options_update_bridge_system`]
//! through egui's per-context temporary data: a status snapshot one way, button requests the
//! other.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::CvarRegistry;
use etgold_update::{Install, Phase, Target};
use tracing::warn;

use crate::diagnostics::{CLIENT_VERSION, UpdateState, open_external, start_update_check};
use crate::i18n::{tr, tr_fmt};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_menu_frame, et_primary_button,
    et_subwindow, et_titlebar,
};
use crate::ui::{ConsoleState, CvarStore, UiOverlays, UiScreen};

/// egui temp-data key of the [`UpdateOptionsView`] snapshot.
const OPTIONS_VIEW_ID: &str = "etgold_update_options_view";
/// egui temp-data key set by the Options "Check for Updates" button.
const CHECK_REQUEST_ID: &str = "etgold_update_check_request";
/// egui temp-data key set by the Options "View Update" button.
const OPEN_DIALOG_REQUEST_ID: &str = "etgold_update_open_dialog_request";

/// The update dialog's fill: [`egui_colors::ET_WINDOW_INGAME_BG`]'s tone, fully opaque.
const DIALOG_FILL: egui::Color32 = egui::Color32::from_rgb(8, 10, 8);

/// The update dialog, the main-menu update button and the Options bridge.
pub struct EtUpdateUiPlugin;

impl Plugin for EtUpdateUiPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            EguiPrimaryContextPass,
            (options_update_bridge_system, render_update_menu_system).chain(),
        );
    }
}

/// What the Options section shows, published each frame while Options is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateOptionsView {
    /// One-line status ("Up to date", "ETGold 1.2.3 is available", ...).
    pub status: String,
    /// A check or download is running.
    pub busy: bool,
    /// The newer release on offer.
    pub available: Option<String>,
    /// Options is open over the main menu (the dialog can open).
    pub on_main_menu: bool,
    /// The repository being checked.
    pub repository: String,
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// One-line status of the update session.
#[must_use]
pub fn status_text(phase: &Phase) -> String {
    match phase {
        Phase::Idle => tr("Not checked yet this session."),
        Phase::Checking => tr("Checking for updates…"),
        Phase::UpToDate(_) => tr("ETGold is up to date."),
        Phase::Unavailable(error) => tr_fmt("Update check failed: %s", &[error.as_str()]),
        Phase::Available { version, .. } => {
            tr_fmt("ETGold %s is available.", &[version.to_string().as_str()])
        }
        Phase::Downloading {
            version,
            done,
            total,
            ..
        } => match total {
            Some(total) if *total > 0 => tr_fmt(
                "Downloading ETGold %s… %s%",
                &[
                    version.to_string().as_str(),
                    (done * 100 / total).to_string().as_str(),
                ],
            ),
            _ => tr_fmt("Downloading ETGold %s…", &[version.to_string().as_str()]),
        },
        Phase::ReadyToRestart { version, .. } => tr_fmt(
            "ETGold %s is installed. Restart to finish.",
            &[version.to_string().as_str()],
        ),
        Phase::InstallerReady { version, .. } => tr_fmt(
            "The ETGold %s installer is ready.",
            &[version.to_string().as_str()],
        ),
        Phase::Failed { version, .. } => tr_fmt(
            "ETGold %s could not be installed.",
            &[version.to_string().as_str()],
        ),
    }
}

/// How the offered release would be installed, for the dialog.
#[must_use]
pub fn install_text(install: &Install) -> String {
    match install {
        Install::InPlace(Target::Bundle(_)) => tr(
            "ETGold downloads the signed ETGold.app, checks it against the release's SHA-256 \
             checksums and its code signature, then replaces this copy. Restart to finish.",
        ),
        Install::InPlace(_) => tr(
            "ETGold downloads the release, checks it against the release's SHA-256 checksums, \
             then replaces this copy. Restart to finish.",
        ),
        Install::Installer { .. } => tr(
            "ETGold downloads the signed installer and checks it against the release's SHA-256 \
             checksums. ETGold then quits so the installer can update it.",
        ),
        Install::Manual(reason) => reason.clone(),
    }
}

/// The main-menu update button label, when an update is on offer.
#[must_use]
pub fn menu_button_label(phase: &Phase) -> Option<String> {
    match phase {
        Phase::Available { version, .. } => {
            Some(tr_fmt("UPDATE TO %s", &[version.to_string().as_str()]))
        }
        Phase::Downloading { done, total, .. } => Some(match total {
            Some(total) if *total > 0 => tr_fmt(
                "UPDATING… %s%",
                &[(done * 100 / total).to_string().as_str()],
            ),
            _ => tr("UPDATING…"),
        }),
        Phase::ReadyToRestart { .. } => Some(tr("RESTART TO UPDATE")),
        Phase::InstallerReady { .. } => Some(tr("INSTALL UPDATE")),
        Phase::Failed { .. } => Some(tr("UPDATE FAILED")),
        Phase::Idle | Phase::Checking | Phase::UpToDate(_) | Phase::Unavailable(_) => None,
    }
}

/// Whether the update button or dialog is drawn: only on [`UiScreen::MainMenu`] (never while
/// connecting to, downloading for or playing on a server), with the dialog open or a
/// non-dismissed button to show.
#[must_use]
pub fn update_prompt_visible(
    screen: UiScreen,
    phase: &Phase,
    dialog_open: bool,
    dismissed: bool,
) -> bool {
    screen == UiScreen::MainMenu
        && (dialog_open || (menu_button_label(phase).is_some() && !dismissed))
}

/// The Options "UPDATES" section: the `com_updatecheck` toggle, the current version and status,
/// and the manual **Check for Updates** button. Called from the settings window.
pub fn render_options_update_section(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    let view = ui
        .ctx()
        .data(|data| data.get_temp::<UpdateOptionsView>(egui::Id::new(OPTIONS_VIEW_ID)))
        .unwrap_or_default();
    et_subwindow(ui, &tr("UPDATES"), |ui| {
        let mut auto = cvars.get_bool("com_updatecheck").unwrap_or(false);
        if ui
            .checkbox(
                &mut auto,
                tr("Check for updates when ETGold starts (com_updatecheck)"),
            )
            .changed()
        {
            let _ = cvars.set("com_updatecheck", if auto { "1" } else { "0" });
        }
        ui.label(tr_fmt("Current version: ETGold %s", &[CLIENT_VERSION]));
        if !view.status.is_empty() {
            ui.label(
                egui::RichText::new(&view.status).color(if view.available.is_some() {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::TEXT_PARCHMENT
                }),
            );
        }
        ui.horizontal(|ui| {
            let check = ui
                .add_enabled_ui(!view.busy, |ui| {
                    et_button(ui, &tr("CHECK FOR UPDATES"), egui::vec2(150.0, 22.0))
                })
                .inner;
            if check.clicked() {
                ui.ctx()
                    .data_mut(|data| data.insert_temp(egui::Id::new(CHECK_REQUEST_ID), true));
            }
            if view.available.is_some() {
                let open = ui
                    .add_enabled_ui(view.on_main_menu, |ui| {
                        et_primary_button(ui, &tr("VIEW UPDATE"), egui::vec2(120.0, 22.0))
                    })
                    .inner
                    .on_disabled_hover_text(tr(
                        "Updates install from the main menu, never during a match.",
                    ));
                if open.clicked() {
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(egui::Id::new(OPEN_DIALOG_REQUEST_ID), true);
                    });
                }
            }
        });
        if !view.repository.is_empty() {
            ui.label(
                egui::RichText::new(tr_fmt("Releases: %s", &[view.repository.as_str()]))
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
            );
        }
    });
}

/// Takes and clears an egui temp-data request flag.
fn take_request(ctx: &egui::Context, key: &str) -> bool {
    let id = egui::Id::new(key);
    ctx.data_mut(|data| {
        let requested = data.get_temp::<bool>(id).unwrap_or(false);
        data.remove::<bool>(id);
        requested
    })
}

/// Serves the Options section: applies its button requests and publishes its status snapshot.
pub fn options_update_bridge_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    cvars: Res<CvarStore>,
    mut state: ResMut<UpdateState>,
    mut console: ResMut<ConsoleState>,
) {
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let on_main_menu = *screen.get() == UiScreen::MainMenu;
    if take_request(ctx, CHECK_REQUEST_ID) {
        start_update_check(&mut state, &cvars.0, &mut console);
    }
    if take_request(ctx, OPEN_DIALOG_REQUEST_ID) && on_main_menu {
        overlays.show_settings = false;
        state.dialog_open = true;
        state.dismissed = false;
    }
    if !overlays.show_settings {
        return;
    }
    let phase = state.phase();
    let view = UpdateOptionsView {
        status: status_text(&phase),
        busy: phase.is_busy(),
        available: phase.version().map(|version| version.to_string()),
        on_main_menu,
        repository: state.repository_url(),
    };
    ctx.data_mut(|data| data.insert_temp(egui::Id::new(OPTIONS_VIEW_ID), view));
}

/// Something the menu asked for this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuAction {
    OpenDialog,
    Dismiss,
    Close,
    Check,
    Download,
    Cancel,
    Finish,
    OpenPage,
    CopyPage,
}

/// The main-menu update button and the update dialog.
pub fn render_update_menu_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    cvars: Res<CvarStore>,
    mut state: ResMut<UpdateState>,
    mut console: ResMut<ConsoleState>,
    mut exit: MessageWriter<AppExit>,
    (mut config_state, binds): (
        Option<ResMut<crate::config::ConfigState>>,
        Option<Res<crate::input::binds::KeyBindTable>>,
    ),
) {
    let screen = *screen.get();
    let phase = state.phase();
    if !update_prompt_visible(screen, &phase, state.dialog_open, state.dismissed) {
        return;
    }
    let label = menu_button_label(&phase);
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut actions: Vec<MenuAction> = Vec::new();

    if let Some(label) = label
        .as_ref()
        .filter(|_| !state.dialog_open && !state.dismissed)
    {
        egui::Area::new(egui::Id::new("etgold_update_button"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 12.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                et_menu_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, label, egui::vec2(160.0, 24.0)).clicked() {
                            actions.push(MenuAction::OpenDialog);
                        }
                        if et_cancel_button(ui, "X", egui::vec2(24.0, 24.0))
                            .on_hover_text(tr("Dismiss"))
                            .clicked()
                        {
                            actions.push(MenuAction::Dismiss);
                        }
                    });
                });
            });
    }

    if state.dialog_open {
        let page = state.release_page();
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            actions.push(MenuAction::Close);
        }
        let viewport = ctx.content_rect().size();
        let width = (viewport.x - 24.0).clamp(320.0, 500.0);
        egui::Window::new(tr("ETGOLD UPDATE"))
            .id(egui::Id::new("etgold_update_dialog"))
            .title_bar(false)
            // Opaque: the dialog sits over the main-menu logo, which bled through the
            // translucent in-game fill and hid the crimson error text.
            .frame(et_ingame_frame().fill(DIALOG_FILL))
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(width)
            .max_width(width)
            .show(ctx, |ui| {
                et_titlebar(ui, &tr("ETGOLD UPDATE"), |ui| {
                    if et_cancel_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                        actions.push(MenuAction::Close);
                    }
                });
                ui.add_space(6.0);
                render_dialog_body(ui, &phase, &page, &mut actions);
            });
    }

    for action in actions {
        match action {
            MenuAction::OpenDialog => state.dialog_open = true,
            MenuAction::Dismiss => state.dismissed = true,
            MenuAction::Close => state.dialog_open = false,
            MenuAction::Check => {
                start_update_check(&mut state, &cvars.0, &mut console);
            }
            MenuAction::Download => {
                if !state.start_download(screen) {
                    console.push_line("^3update: nothing can be downloaded right now");
                }
            }
            MenuAction::Cancel => {
                state.cancel_download();
            }
            MenuAction::Finish => {
                // Write the config (and drop `profile.pid`) before the updater restarts us.
                if let (Some(config), Some(binds)) = (config_state.as_deref_mut(), binds.as_deref())
                {
                    config.prepare_handoff(&cvars.0, binds);
                }
                match state.finish(screen) {
                    Ok(()) => {
                        console.push_line("update: restarting into the new ETGold");
                        exit.write(AppExit::Success);
                    }
                    Err(err) => console.push_line(format!("^1update: {err}")),
                }
            }
            MenuAction::OpenPage => {
                let page = state.release_page();
                if let Err(err) = open_external(&page) {
                    warn!("couldn't open {page}: {err}");
                    console.push_line(format!("^3update: couldn't open {page}: {err}"));
                }
            }
            MenuAction::CopyPage => {
                let page = state.release_page();
                ctx.copy_text(page.clone());
                console.push_line(format!("update: copied {page}"));
            }
        }
    }
}

fn button(ui: &mut egui::Ui, label: &str, action: MenuAction, actions: &mut Vec<MenuAction>) {
    if et_button(ui, label, egui::vec2(120.0, 24.0)).clicked() {
        actions.push(action);
    }
}

fn primary(ui: &mut egui::Ui, label: &str, action: MenuAction, actions: &mut Vec<MenuAction>) {
    if et_primary_button(ui, label, egui::vec2(160.0, 24.0)).clicked() {
        actions.push(action);
    }
}

fn error_label(ui: &mut egui::Ui, message: &str) {
    ui.label(egui::RichText::new(message).color(egui_colors::ACCENT_CRIMSON));
}

/// The dialog's body for `phase`; buttons push [`MenuAction`]s.
fn render_dialog_body(ui: &mut egui::Ui, phase: &Phase, page: &str, actions: &mut Vec<MenuAction>) {
    ui.label(tr_fmt("You are running ETGold %s.", &[CLIENT_VERSION]));
    ui.label(
        egui::RichText::new(status_text(phase))
            .strong()
            .color(egui_colors::ACCENT_GOLD),
    );
    ui.add_space(4.0);
    let mut manual = false;
    // The footer leaves out what the body already offers (no duplicate buttons).
    let mut page_in_body = false;
    let mut close_in_body = false;
    match phase {
        Phase::Idle | Phase::UpToDate(_) => {
            ui.horizontal(|ui| button(ui, &tr("CHECK AGAIN"), MenuAction::Check, actions));
        }
        Phase::Checking => {
            ui.spinner();
        }
        Phase::Unavailable(_) => {
            ui.horizontal(|ui| button(ui, &tr("RETRY"), MenuAction::Check, actions));
        }
        Phase::Available { install, .. } => {
            ui.label(install_text(install));
            ui.add_space(4.0);
            match install {
                Install::InPlace(_) => ui.horizontal(|ui| {
                    primary(ui, &tr("DOWNLOAD & INSTALL"), MenuAction::Download, actions);
                }),
                Install::Installer { .. } => ui.horizontal(|ui| {
                    primary(ui, &tr("DOWNLOAD INSTALLER"), MenuAction::Download, actions);
                }),
                Install::Manual(_) => {
                    manual = true;
                    page_in_body = true;
                    ui.horizontal(|ui| {
                        primary(ui, &tr("OPEN RELEASE PAGE"), MenuAction::OpenPage, actions);
                    })
                }
            };
        }
        Phase::Downloading { done, total, .. } => {
            let (fraction, text) = match total {
                Some(total) if *total > 0 => (
                    (*done as f32 / *total as f32).clamp(0.0, 1.0),
                    format!("{} / {}", megabytes(*done), megabytes(*total)),
                ),
                _ => (0.0, megabytes(*done)),
            };
            // Sharp, gold-on-panel bar (like the pak download bar) that reads over the menu
            // backdrop; egui's default track is near-invisible on the translucent frame.
            ui.scope(|ui| {
                ui.visuals_mut().extreme_bg_color = egui_colors::BG_PANEL;
                ui.add(
                    egui::ProgressBar::new(fraction)
                        .text(text)
                        .fill(egui_colors::ACCENT_GOLD.gamma_multiply(0.55))
                        .corner_radius(0)
                        .desired_height(18.0)
                        .desired_width(ui.available_width()),
                );
            });
            ui.label(
                egui::RichText::new(tr(
                    "The download is checked against the release's SHA-256 checksums before \
                     anything is replaced.",
                ))
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.horizontal(|ui| button(ui, &tr("CANCEL"), MenuAction::Cancel, actions));
        }
        Phase::ReadyToRestart { .. } => {
            ui.label(tr(
                "The update is installed. Your configs, profiles and game files are unchanged.",
            ));
            ui.horizontal(|ui| {
                primary(ui, &tr("RESTART TO UPDATE"), MenuAction::Finish, actions);
                button(ui, &tr("LATER"), MenuAction::Close, actions);
            });
            close_in_body = true;
        }
        Phase::InstallerReady { .. } => {
            ui.label(tr(
                "ETGold quits and the installer updates it, then starts the new version.",
            ));
            ui.horizontal(|ui| {
                primary(ui, &tr("INSTALL NOW"), MenuAction::Finish, actions);
                button(ui, &tr("LATER"), MenuAction::Close, actions);
            });
            close_in_body = true;
        }
        Phase::Failed { message, .. } => {
            error_label(ui, message);
            ui.add_space(4.0);
            ui.horizontal(|ui| primary(ui, &tr("RETRY"), MenuAction::Download, actions));
            manual = true;
        }
    }
    ui.add_space(8.0);
    ui.separator();
    if manual {
        ui.label(
            egui::RichText::new(tr("Download the release yourself from:"))
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
        );
    }
    ui.label(
        egui::RichText::new(page)
            .size(11.0)
            .color(egui_colors::TEXT_MUTED),
    );
    ui.horizontal(|ui| {
        if !page_in_body {
            button(ui, &tr("OPEN RELEASE PAGE"), MenuAction::OpenPage, actions);
        }
        button(ui, &tr("COPY LINK"), MenuAction::CopyPage, actions);
        if !close_in_body {
            button(ui, &tr("CLOSE"), MenuAction::Close, actions);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_update::Version;
    use std::path::PathBuf;

    fn v() -> Version {
        Version::parse("9.9.9").unwrap()
    }

    #[test]
    fn menu_labels_and_statuses_follow_the_phase() {
        assert_eq!(menu_button_label(&Phase::Idle), None);
        assert_eq!(menu_button_label(&Phase::UpToDate(None)), None);
        let available = Phase::Available {
            version: v(),
            install: Install::Installer { all_users: false },
        };
        assert_eq!(
            menu_button_label(&available).as_deref(),
            Some("UPDATE TO 9.9.9")
        );
        assert_eq!(status_text(&available), "ETGold 9.9.9 is available.");
        let downloading = Phase::Downloading {
            version: v(),
            install: Install::Installer { all_users: false },
            done: 50,
            total: Some(200),
        };
        assert_eq!(
            menu_button_label(&downloading).as_deref(),
            Some("UPDATING… 25%")
        );
        assert!(status_text(&downloading).contains("25%"));
        let ready = Phase::ReadyToRestart {
            version: v(),
            exe: PathBuf::from("etgold"),
        };
        assert_eq!(
            menu_button_label(&ready).as_deref(),
            Some("RESTART TO UPDATE")
        );
        assert_eq!(
            install_text(&Install::Manual("Read-only.".to_owned())),
            "Read-only."
        );
        let bundle = Install::InPlace(Target::Bundle(PathBuf::new()));
        assert!(install_text(&bundle).contains("signature"));
    }

    #[test]
    fn update_prompts_never_show_outside_the_main_menu() {
        let available = Phase::Available {
            version: v(),
            install: Install::InPlace(Target::Portable(PathBuf::from("etgold"))),
        };
        let screens = [
            UiScreen::FirstLaunchWizard,
            UiScreen::MainMenu,
            UiScreen::ServerBrowser,
            UiScreen::Connecting,
            UiScreen::Downloading,
            UiScreen::InGame,
        ];
        for screen in screens {
            let main = screen == UiScreen::MainMenu;
            for dialog_open in [false, true] {
                assert_eq!(
                    update_prompt_visible(screen, &available, dialog_open, false),
                    main,
                    "{screen:?} dialog_open={dialog_open}"
                );
            }
        }
        // On the main menu: a dismissed button stays hidden until the dialog is reopened, and
        // nothing shows without an update on offer.
        assert!(!update_prompt_visible(
            UiScreen::MainMenu,
            &available,
            false,
            true
        ));
        assert!(update_prompt_visible(
            UiScreen::MainMenu,
            &available,
            true,
            true
        ));
        assert!(!update_prompt_visible(
            UiScreen::MainMenu,
            &Phase::UpToDate(Some(v())),
            false,
            false
        ));
    }
}
