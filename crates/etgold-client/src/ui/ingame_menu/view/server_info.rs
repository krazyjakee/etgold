use bevy_egui::egui;
use etgold_cvar::InfoString;
use etgold_net::{EtGoldServerMode, StatusPlayer, parse_etgold_server_info};

use crate::bridge::ClientGameSession;
use crate::i18n::{tr, tr_fmt, tr_noop};
use crate::ui::browser::render_server_details;
use crate::ui::theme::{egui_colors, et_subwindow, label_quake_colored};
use crate::ui::vote_menu::{self, CS_SERVERTOGGLES, clean_player_name};

pub(super) struct LiveServer {
    pub(super) serverinfo: InfoString,
    pub(super) disabled_votes: u32,
    pub(super) toggles: u32,
    pub(super) is_native: bool,
    pub(super) address: Option<std::net::SocketAddr>,
    /// Game module the server runs and the release it advertises (`"No Quarter 1.2.9"`).
    pub(super) mod_label: String,
    /// `(client_num, name, team label)`, sorted by clean name.
    pub(super) players: Vec<(i32, String, &'static str)>,
    pub(super) status_players: Vec<StatusPlayer>,
}

/// Whether the connected server runs ETGold Native mode (`CS_SYSTEMINFO` `etgold_profile native`
/// or `CS_SERVERINFO` `etgold_mode native`).
#[must_use]
pub(in crate::ui::ingame_menu) fn is_native_server(
    state_native: bool,
    serverinfo: &InfoString,
) -> bool {
    state_native || parse_etgold_server_info(serverinfo).0 == Some(EtGoldServerMode::Native)
}

#[must_use]
pub(super) const fn team_label(team: etgold_cgame::Team) -> &'static str {
    match team {
        etgold_cgame::Team::Axis => tr_noop("Axis"),
        etgold_cgame::Team::Allies => tr_noop("Allies"),
        etgold_cgame::Team::Spectator => tr_noop("Spec"),
        _ => "",
    }
}

pub(super) fn live_server(session: &ClientGameSession) -> LiveServer {
    let gamestate = session.net.as_ref().and_then(|n| n.gamestate());
    let serverinfo = gamestate.map(|g| g.server_info()).unwrap_or_default();
    let toggles = gamestate
        .zip(
            session
                .cgame
                .state
                .wire_configstring_index(CS_SERVERTOGGLES),
        )
        .and_then(|(g, index)| g.configstrings.get(&index))
        .map_or(0, |cs| vote_menu::server_toggles(cs));
    let state = &session.cgame.state;
    let mut players: Vec<(i32, String, &'static str)> = state
        .players
        .values()
        .map(|p| (p.client_num, p.name.clone(), team_label(p.team)))
        .collect();
    players.sort_by_key(|(_, name, _)| clean_player_name(name).to_ascii_lowercase());
    let status_players = state
        .players
        .values()
        .map(|p| StatusPlayer {
            score: p.score,
            ping: p.ping,
            name: p.name.clone(),
        })
        .collect();
    let is_native = is_native_server(state.server_etgold_native, &serverinfo);
    let mod_name = state.game_profile.capabilities().display_name;
    let mod_label = match state.mod_flags.mod_version.as_deref() {
        Some(version) => format!("{mod_name} {version}"),
        None => mod_name.to_owned(),
    };
    LiveServer {
        disabled_votes: vote_menu::vote_flags(&serverinfo),
        serverinfo,
        toggles,
        is_native,
        address: session
            .net
            .as_ref()
            .and_then(etgold_net::NetClient::server_addr),
        mod_label,
        players,
        status_players,
    }
}

/// Renders the `ServerInfo` subpage showing hostname, address, players, and serverinfo cvars.
pub(super) fn render_server_info_page(ctx: &egui::Context, ui: &mut egui::Ui, live: &LiveServer) {
    ui.set_min_width((ctx.content_rect().width() - 48.0).clamp(380.0, 620.0));
    et_subwindow(ui, &tr("SERVER"), |ui| {
        if let Some(name) = live.serverinfo.get("sv_hostname") {
            label_quake_colored(ui, name);
        }
        if let Some(addr) = live.address {
            ui.label(
                egui::RichText::new(addr.to_string())
                    .monospace()
                    .color(egui_colors::TEXT_MUTED),
            );
        }
        ui.label(
            egui::RichText::new(tr_fmt("Mod: %s", &[&live.mod_label]))
                .color(egui_colors::TEXT_MUTED),
        );
    });
    ui.add_space(6.0);
    et_subwindow(ui, &tr("PLAYERS & CVARS"), |ui| {
        render_server_details(
            ui,
            "ingame_serverinfo",
            &live.status_players,
            Some(&live.serverinfo),
        );
    });
}
