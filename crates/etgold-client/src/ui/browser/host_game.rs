//! Host Game shares the installed map picker with Explore Map.
use etgold_net::TerritoryMode;
use etgold_server::{BotDifficulty, NATIVE_MAX_CLIENTS};

use super::*;
use crate::bridge::hosting::{Access, HostSettings, HostedGame};
use crate::bridge::net_loop::{self, LinkPhase};
use crate::bridge::offline::OfflinePlayer;

#[derive(Resource, Default)]
pub(super) struct HostMenu {
    settings: HostSettings,
    error: Option<String>,
    game: Option<HostedGame>,
    joined: bool,
    mode_probe: Option<bevy::tasks::Task<bool>>,
    selected: Option<(usize, String)>,
}

impl HostMenu {
    pub fn busy(&self) -> bool {
        self.game.is_some()
    }

    pub fn probing(&self) -> bool {
        self.mode_probe.is_some()
    }

    pub fn start(&mut self, map: Option<&str>, vfs: Option<&etgold_vfs::Vfs>) {
        if self.busy() {
            return;
        }
        let Some(map) = map.and_then(crate::ui::vote_menu::sanitize_vote_map_name) else {
            self.error = Some(tr("Select a valid map name."));
            return;
        };
        let Some(vfs) = vfs else {
            self.error = Some(tr("No game data mounted."));
            return;
        };
        self.error = None;
        match HostedGame::start(&self.settings, vfs.config(), map) {
            Ok(game) => self.game = Some(game),
            Err(err) => self.error = Some(err),
        }
    }

    // Only EGW maps with authored territory regions support the three territory presets.
    // Read just the text manifest off-thread, never the geometry sidecar.
    fn select_modes(&mut self, map: Option<&str>, world: Option<&Arc<etgold_vfs::Vfs>>) {
        let selection = world
            .zip(map)
            .map(|(vfs, name)| (Arc::as_ptr(vfs) as usize, name));
        if self
            .selected
            .as_ref()
            .map(|(id, name)| (*id, name.as_str()))
            != selection
        {
            self.settings.territory = None;
            self.selected = selection.map(|(id, name)| (id, name.to_owned()));
            self.mode_probe = world.zip(map).and_then(|(vfs, name)| {
                let pool = bevy::tasks::AsyncComputeTaskPool::try_get()?;
                let vfs = Arc::clone(vfs);
                let path = format!("maps/{name}.egw");
                Some(pool.spawn(async move {
                    vfs.read_discoverable_text(&path)
                        .ok()
                        .and_then(|text| etgold_bsp::EgwManifest::parse(&text).ok())
                        .is_some_and(|manifest| !manifest.territories.is_empty())
                }))
            });
        }
        if let Some(task) = &mut self.mode_probe
            && let Some(territories) = bevy::tasks::futures::check_ready(task)
        {
            self.mode_probe = None;
            self.settings.territory = territories.then_some(TerritoryMode::Territory);
        }
    }

    pub fn render(
        &mut self,
        ui: &mut egui::Ui,
        map: Option<&str>,
        world: Option<&Arc<etgold_vfs::Vfs>>,
    ) {
        self.select_modes(map, world);
        et_subwindow(ui, &tr("MATCH SETTINGS"), |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 5.0);
            if let Some(game) = &self.game {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(if game.stopping() {
                        tr("Stopping server...")
                    } else {
                        tr("Starting server...")
                    });
                });
                ui.label(crate::ui::map_label(map.unwrap_or_default()));
                return;
            }
            let settings = &mut self.settings;
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 12.0) / 3.0;
                for (access, label) in [
                    (Access::Local, tr("LOCAL")),
                    (Access::Lan, tr("LAN")),
                    (Access::Internet, tr("INTERNET")),
                ] {
                    if et_tab_button(ui, &label, settings.access == access, egui::vec2(w, 24.0))
                        .clicked()
                    {
                        settings.access = access;
                    }
                }
            });
            let hint = match settings.access {
                Access::Local => tr("Only you and your bots can join."),
                Access::Lan => tr("Players on your LAN can join with ETGold and the same map."),
                Access::Internet => tr(
                    "Public server listing. Allow the UDP port through your router. Guests need ETGold and the same map.",
                ),
            };
            ui.label(
                egui::RichText::new(hint)
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            let width = (ui.available_width() - 104.0).clamp(90.0, 260.0);
            egui::Grid::new("host_settings")
                .num_columns(2)
                .spacing([8.0, 5.0])
                .show(ui, |ui| {
                    ui.label(tr("Server name"));
                    ui.add(
                        egui::TextEdit::singleline(&mut settings.hostname)
                            .char_limit(64)
                            .desired_width(width),
                    );
                    ui.end_row();
                    if settings.access != Access::Local {
                        ui.label(tr("Password"));
                        ui.add(
                            egui::TextEdit::singleline(&mut settings.password)
                                .password(true)
                                .char_limit(32)
                                .desired_width(width)
                                .hint_text(tr("Optional")),
                        );
                        ui.end_row();
                        ui.label(tr("UDP port"));
                        ui.add(egui::DragValue::new(&mut settings.port).range(1..=u16::MAX));
                        ui.end_row();
                    }
                    ui.label(tr("Game mode"));
                    if let Some(mode) = settings.territory {
                        egui::ComboBox::from_id_salt("host_mode")
                            .width(width)
                            .selected_text(tr(mode.display_name()))
                            .show_ui(ui, |ui| {
                                for mode in [
                                    TerritoryMode::Territory,
                                    TerritoryMode::Frontline,
                                    TerritoryMode::Conquest,
                                ] {
                                    ui.selectable_value(
                                        &mut settings.territory,
                                        Some(mode),
                                        tr(mode.display_name()),
                                    );
                                }
                            });
                    } else if self.mode_probe.is_some() {
                        ui.label(tr("Map default"));
                    } else {
                        ui.label(tr("Objective"));
                    }
                    ui.end_row();
                    ui.label(tr("Time limit"));
                    ui.add(
                        egui::DragValue::new(&mut settings.minutes)
                            .range(0..=120)
                            .suffix(tr(" min")),
                    )
                    .on_hover_text(tr("Set to 0 for no time limit."));
                    ui.end_row();
                    ui.label(tr("Max players"));
                    ui.add(
                        egui::DragValue::new(&mut settings.players).range(1..=NATIVE_MAX_CLIENTS),
                    );
                    ui.end_row();
                    let cap = settings.players.saturating_sub(1);
                    settings.bots = settings.bots.min(cap);
                    ui.label(tr("Bots"));
                    ui.add(egui::DragValue::new(&mut settings.bots).range(0..=cap))
                        .on_hover_text(tr("Bots count towards the player limit."));
                    ui.end_row();
                    ui.label(tr("Bot skill"));
                    ui.add_enabled_ui(settings.bots > 0, |ui| {
                        egui::ComboBox::from_id_salt("host_skill")
                            .width(width)
                            .selected_text(tr(settings.difficulty.as_str()))
                            .show_ui(ui, |ui| {
                                for tier in BotDifficulty::ALL {
                                    ui.selectable_value(
                                        &mut settings.difficulty,
                                        tier,
                                        tr(tier.as_str()),
                                    );
                                }
                            });
                    });
                    ui.end_row();
                });
            if let Some(err) = &self.error {
                ui.colored_label(egui_colors::ACCENT_GOLD, err);
            }
        });
    }
}

/// Poll without blocking the render thread. Closing the picker during startup cancels the
/// pending join. Once connected, the link owns the server across in-game menu and map changes.
#[allow(clippy::too_many_arguments)]
pub(super) fn update_host_system(
    mut host: ResMut<HostMenu>,
    mut picker: ResMut<MapExplorerState>,
    screen: Res<State<UiScreen>>,
    session: Option<ResMut<ClientGameSession>>,
    mut offline: Option<ResMut<OfflinePlayer>>,
    cvars: Res<CvarStore>,
    time: Res<Time<Real>>,
) {
    let Some(mut session) = session else { return };
    let open = picker.open && picker.hosting && *screen.get() == UiScreen::MainMenu;
    if !open
        && (host.settings.access != Access::Local
            || !host.settings.password.is_empty()
            || host.error.is_some())
    {
        host.settings.access = Access::Local;
        host.settings.password.clear();
        host.error = None;
    }
    if !host.busy() {
        return;
    }
    let host = &mut *host;
    let Some(game) = host.game.as_mut() else {
        return;
    };
    if (host.joined && !session.link.hosted)
        || (!host.joined && (!open || session.link.phase != LinkPhase::Idle))
    {
        game.stop();
    }
    if game.finished() {
        let cancelled = game.stopping();
        let result = game.join();
        if !cancelled {
            let reason = result.err().unwrap_or_else(|| tr("Hosted server stopped."));
            if host.joined {
                session.link.drop_reason = Some(reason);
            } else {
                host.error = Some(reason);
            }
        }
        host.game = None;
        host.joined = false;
        return;
    }
    if !host.joined
        && !game.stopping()
        && let Some(addr) = game.address()
    {
        let password = if host.settings.access == Access::Local {
            ""
        } else {
            &host.settings.password
        };
        match net_loop::connect_hosted(
            &mut session,
            &cvars.0,
            addr,
            password,
            time.elapsed_secs_f64(),
        ) {
            Ok(()) => {
                if let Some(player) = offline.as_deref_mut() {
                    player.stop();
                }
                host.joined = true;
                host.settings.password.clear();
                picker.close_modal();
            }
            Err(err) => {
                game.stop();
                host.error = Some(err);
            }
        }
    }
}

pub(super) fn shutdown_host_system(exits: MessageReader<AppExit>, mut host: ResMut<HostMenu>) {
    if !exits.is_empty() {
        // Drop joins the worker, including its final disconnects and persistence flush.
        host.game = None;
    }
}
