//! Deterministic UI view-model population and logo layout measurement for `--screenshot-screen`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_cgame::{GameStateKind, PlayerInfo, Team as CgTeam};

use crate::bridge::ClientGameSession;
use crate::screenshot::{LogoLayoutMeta, ScreenshotScreen};
use crate::ui::debriefing::{DebriefingState, KillStats, MapVoteEntry};
use crate::ui::ingame_menu::{IngameMenuState, IngamePage};
use crate::ui::menu_backdrop::BackdropLayer;
use crate::ui::vfs_assets::{UiVfsImages, VfsImageSlot};
use crate::ui::wizard::WizardIdentity;
use crate::ui::{
    ChatChannel, ChatEntry, CvarStore, HudViewModel, KillFeedEntry, LimboViewModel,
    MapExplorerState, MapMarker, MapMarkerKind, ModCompatibility, PlayerClass, ScoreboardPlayer,
    ScoreboardViewModel, ServerBrowserState, ServerEntry, SpawnPointPin, Team, UiOverlays,
    UiScreen, WizardState,
};

use super::ScreenshotCaptureState;
use crate::LaunchArgs;

#[derive(SystemParam)]
pub(super) struct ScreenshotUiState<'w> {
    next_screen: ResMut<'w, NextState<UiScreen>>,
    overlays: ResMut<'w, UiOverlays>,
    ingame_menu: ResMut<'w, IngameMenuState>,
    map_explorer: ResMut<'w, MapExplorerState>,
    wizard: ResMut<'w, WizardState>,
    cvars: Res<'w, CvarStore>,
    browser: ResMut<'w, ServerBrowserState>,
    limbo: ResMut<'w, LimboViewModel>,
    hud: ResMut<'w, HudViewModel>,
    scoreboard: ResMut<'w, ScoreboardViewModel>,
    debrief: ResMut<'w, DebriefingState>,
    session: ResMut<'w, ClientGameSession>,
}

fn populate_sample_browser(browser: &mut ServerBrowserState) {
    if !browser.servers.is_empty() {
        return;
    }
    let samples = [
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 27960),
            "^3ETGold ^7Official Oasis #1",
            "oasis",
            "legacy",
            18,
            6,
            32,
            24,
        ),
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11)), 27960),
            "^1Axis ^7vs ^4Allies ^7Goldrush",
            "goldrush",
            "etmain",
            14,
            4,
            24,
            37,
        ),
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12)), 27960),
            "^2Competitive ^7Radar Stopwatch",
            "radar",
            "legacy",
            12,
            0,
            16,
            19,
        ),
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 13)), 27960),
            "^6Fueldump ^724/7 Campaign",
            "fueldump",
            "legacy",
            22,
            2,
            32,
            48,
        ),
    ];
    for (address, hostname, map_name, fs_game, humans, bots, max_players, ping_ms) in samples {
        browser.servers.push(ServerEntry {
            address,
            hostname: hostname.to_owned(),
            map_name: map_name.to_owned(),
            fs_game: fs_game.to_owned(),
            human_players: humans,
            bot_players: bots,
            max_players,
            ping_ms,
            pure: true,
            needs_password: false,
            punkbuster: false,
            compatibility: ModCompatibility::classify(fs_game),
            etgold_mode: None,
            etgold_min: None,
        });
    }
    browser.selected = browser.servers.first().map(|s| s.address);
    browser.status_message = "4 servers listed (deterministic preview)".to_owned();
}

fn populate_sample_hud(hud: &mut HudViewModel) {
    if hud.health > 0 {
        return;
    }
    hud.health = 112;
    hud.max_health = 125;
    hud.stamina = 0.82;
    hud.ammo_clip = 28;
    hud.ammo_reserve = 96;
    hud.weapon_name = "MP40".to_owned();
    hud.charge_fraction = 0.75;
    hud.xp = 240;
    hud.rank = 3;
    hud.rank_name = "Sergeant".to_owned();
    hud.team = Team::Axis;
    hud.player_class = PlayerClass::Medic;
    hud.yaw_deg = 45.0;
    hud.reinforce_secs = 14;
    hud.round_time_secs = 412;
    hud.round_limit_secs = 1800;
    hud.feedback.playing = true;
    hud.feedback.free_spectating = false;
    hud.feedback.time_limit_ms = 1_800_000;
    hud.feedback.level_elapsed_ms = 412_000;
    hud.kill_feed.push(KillFeedEntry {
        attacker: "^1Hans".to_owned(),
        victim: "^4Miller".to_owned(),
        weapon: "MP40".to_owned(),
        ttl_secs: 8.0,
    });
    hud.chat_log.push(ChatEntry {
        channel: ChatChannel::Team,
        sender: "^1Klara".to_owned(),
        message: "Hold the Garrison courtyard!".to_owned(),
        ttl_secs: 10.0,
    });
}

fn populate_sample_limbo(limbo: &mut LimboViewModel, map_name: &str) {
    if !limbo.map_name.is_empty() {
        return;
    }
    limbo.selected_team = Team::Allies;
    limbo.selected_class = PlayerClass::Engineer;
    limbo.selected_weapon = "Thompson".to_owned();
    limbo.selected_spawn_id = 1;
    limbo.map_name = map_name.to_owned();
    limbo.map_briefing = "Breach the Old City Wall and destroy both Pak 75mm guns.".to_owned();
    limbo.spawn_points = vec![
        SpawnPointPin {
            id: 1,
            name: "Allied Camp".to_owned(),
            norm_pos: [0.22, 0.78],
            team: Team::Allies,
        },
        SpawnPointPin {
            id: 2,
            name: "Old City".to_owned(),
            norm_pos: [0.48, 0.52],
            team: Team::Allies,
        },
        SpawnPointPin {
            id: 3,
            name: "Axis Garrison".to_owned(),
            norm_pos: [0.78, 0.25],
            team: Team::Axis,
        },
    ];
    limbo.markers = vec![
        MapMarker {
            label: "North Pak 75mm Gun".to_owned(),
            norm_pos: [0.68, 0.30],
            kind: MapMarkerKind::Objective,
            team: Team::Axis,
        },
        MapMarker {
            label: "Old City Wall".to_owned(),
            norm_pos: [0.54, 0.48],
            kind: MapMarkerKind::Hazard,
            team: Team::Allies,
        },
    ];
}

fn populate_sample_scoreboard(scoreboard: &mut ScoreboardViewModel, map_name: &str) {
    if !scoreboard.axis_players.is_empty() || !scoreboard.allies_players.is_empty() {
        return;
    }
    scoreboard.server_name = "^3ETGold ^7Official Oasis".to_owned();
    scoreboard.map_name = map_name.to_owned();
    scoreboard.campaign_name = "North Africa (Map 1/3)".to_owned();
    scoreboard.gametype = "Objective".to_owned();
    scoreboard.axis_score = 1;
    scoreboard.allies_score = 2;
    scoreboard.axis_players = vec![
        ScoreboardPlayer {
            name: "^1Otto".to_owned(),
            class: PlayerClass::Soldier,
            xp: 310,
            kills: 18,
            deaths: 7,
            ping_ms: 28,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^1Klara".to_owned(),
            class: PlayerClass::Medic,
            xp: 265,
            kills: 9,
            deaths: 6,
            ping_ms: 34,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^7[BOT]Weber".to_owned(),
            class: PlayerClass::Engineer,
            xp: 180,
            kills: 5,
            deaths: 9,
            ping_ms: 0,
            ready: true,
            is_bot: true,
        },
    ];
    scoreboard.allies_players = vec![
        ScoreboardPlayer {
            name: "^4Miller".to_owned(),
            class: PlayerClass::Engineer,
            xp: 340,
            kills: 14,
            deaths: 5,
            ping_ms: 21,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^4Carter".to_owned(),
            class: PlayerClass::FieldOps,
            xp: 225,
            kills: 11,
            deaths: 8,
            ping_ms: 42,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^7[BOT]Hayes".to_owned(),
            class: PlayerClass::CovertOps,
            xp: 195,
            kills: 8,
            deaths: 8,
            ping_ms: 0,
            ready: true,
            is_bot: true,
        },
    ];
    scoreboard.spectators = vec!["^3Observer".to_owned()];
}

fn populate_sample_debrief(
    debrief: &mut DebriefingState,
    session: &mut ClientGameSession,
    map_name: &str,
) {
    let st = &mut session.cgame.state;
    if st.match_info.map_name.is_empty() {
        st.match_info.map_name = map_name.to_owned();
    }
    st.match_info.game_state = GameStateKind::Intermission;
    st.match_info.winner = Some(CgTeam::Allies);
    if st.players.is_empty() {
        for (cid, raw) in [
            (0, r"\n\^4Miller\t\2\c\2\r\5\w\8"),
            (1, r"\n\^1Otto\t\1\c\0\r\4\w\3"),
            (2, r"\n\^4Carter\t\2\c\3\r\3\w\8"),
            (3, r"\n\^1Klara\t\1\c\1\r\4\w\3"),
        ] {
            if let Some(info) = PlayerInfo::parse_configstring(cid, raw) {
                st.players.insert(cid, info);
            }
        }
    }
    if debrief.kills.is_empty() {
        debrief.kills.insert(
            0,
            KillStats {
                kills: 24,
                assists: 7,
                deaths: 11,
                gibs: 9,
                ..KillStats::default()
            },
        );
        debrief.kills.insert(
            1,
            KillStats {
                kills: 21,
                assists: 4,
                deaths: 14,
                gibs: 6,
                ..KillStats::default()
            },
        );
        debrief.accuracies.insert(0, (38.5, 22.0));
        debrief.accuracies.insert(1, (34.2, 18.5));
        debrief.times.insert(0, (0, 620, 620));
        debrief.times.insert(1, (620, 0, 620));
        debrief.selected_client = 0;
        debrief.map_vote.maps = vec![
            MapVoteEntry {
                bsp: "goldrush".to_owned(),
                id: 0,
                last_played: 2,
                times_played: 5,
            },
            MapVoteEntry {
                bsp: "radar".to_owned(),
                id: 1,
                last_played: 4,
                times_played: 3,
            },
            MapVoteEntry {
                bsp: "fueldump".to_owned(),
                id: 2,
                last_played: 0,
                times_played: 1,
            },
        ];
        debrief.map_vote.votes = vec![5, 3, 2];
        debrief.map_vote.voters = (10, 12);
    }
    debrief.intermission = true;
    debrief.show = true;
}

/// Deterministically sets UI screens, overlays, and representative view-model state when
/// `--screenshot-screen` is active.
pub(super) fn apply_screenshot_screen_system(
    launch: Res<LaunchArgs>,
    mut state: ResMut<ScreenshotCaptureState>,
    mut ui: ScreenshotUiState,
) {
    let Some(screen) = launch.screenshot_screen else {
        return;
    };
    let map_name = launch.map.as_deref().unwrap_or("oasis");

    // `update_debriefing_system` resets `db.intermission` when offline; re-assert every frame.
    if screen == ScreenshotScreen::Debrief {
        populate_sample_debrief(&mut ui.debrief, &mut ui.session, map_name);
    }
    if screen == ScreenshotScreen::Explore && launch.map.is_none() {
        ui.map_explorer.open_modal();
        ui.map_explorer.scan_if_needed(ui.session.vfs.as_ref());
    }

    if state.screen_configured {
        return;
    }
    state.screen_configured = true;

    *ui.overlays = UiOverlays::default();
    ui.ingame_menu.open = false;
    ui.ingame_menu.page = IngamePage::Main;
    ui.map_explorer.close_modal();
    if screen != ScreenshotScreen::Debrief {
        ui.debrief.intermission = false;
        ui.debrief.show = false;
    }

    match screen {
        ScreenshotScreen::Wizard => {
            ui.next_screen.set(UiScreen::FirstLaunchWizard);
            if ui.wizard.detected.is_empty() {
                ui.wizard.rescan_for_home(&launch.home_path);
            }
            if ui.wizard.identity.is_none() {
                ui.wizard.identity = Some(WizardIdentity::from_cvars(&ui.cvars.0));
            }
        }
        ScreenshotScreen::Main => {
            ui.next_screen.set(UiScreen::MainMenu);
        }
        ScreenshotScreen::Browser => {
            ui.next_screen.set(UiScreen::ServerBrowser);
            populate_sample_browser(&mut ui.browser);
        }
        ScreenshotScreen::Options => {
            ui.next_screen.set(UiScreen::MainMenu);
            ui.overlays.show_settings = true;
        }
        ScreenshotScreen::Explore => {
            if launch.map.is_some() {
                ui.next_screen.set(UiScreen::InGame);
            } else {
                ui.next_screen.set(UiScreen::MainMenu);
                ui.map_explorer.open_modal();
                ui.map_explorer.scan_if_needed(ui.session.vfs.as_ref());
            }
        }
        ScreenshotScreen::Limbo => {
            ui.next_screen.set(UiScreen::InGame);
            ui.overlays.show_limbo = true;
            populate_sample_limbo(&mut ui.limbo, map_name);
        }
        ScreenshotScreen::Hud => {
            ui.next_screen.set(UiScreen::InGame);
            populate_sample_hud(&mut ui.hud);
        }
        ScreenshotScreen::Scoreboard => {
            ui.next_screen.set(UiScreen::InGame);
            ui.overlays.show_scoreboard = true;
            populate_sample_scoreboard(&mut ui.scoreboard, map_name);
        }
        ScreenshotScreen::Esc => {
            ui.next_screen.set(UiScreen::InGame);
            ui.ingame_menu.open = true;
            ui.ingame_menu.page = IngamePage::Main;
        }
        ScreenshotScreen::Debrief => {
            ui.next_screen.set(UiScreen::InGame);
            populate_sample_debrief(&mut ui.debrief, &mut ui.session, map_name);
        }
    }
}

pub(super) fn measure_logo_layout(
    logos: &Query<(&BackdropLayer, &VfsImageSlot, &Node, &Visibility)>,
    ui_images: &UiVfsImages,
    ui_scale: f32,
) -> Option<LogoLayoutMeta> {
    let scale = ui_scale.max(0.01);
    for (layer, slot, node, vis) in logos {
        if *layer != BackdropLayer::Logo || *vis == Visibility::Hidden {
            continue;
        }
        let px = |val: Val| match val {
            Val::Px(v) => v * scale,
            _ => 0.0,
        };
        let rect_x = px(node.left);
        let rect_y = px(node.top);
        let rect_w = px(node.width);
        let rect_h = px(node.height);
        let Some(img) = ui_images.get(&slot.path) else {
            continue;
        };
        let texture_width = img.size.x;
        let texture_height = img.size.y;
        let texture_aspect = texture_width as f32 / texture_height.max(1) as f32;
        let rendered_aspect = if rect_h > 1e-4 { rect_w / rect_h } else { 0.0 };
        return Some(LogoLayoutMeta {
            path: slot.path.clone(),
            texture_width,
            texture_height,
            texture_aspect,
            rect_x,
            rect_y,
            rect_w,
            rect_h,
            rendered_aspect,
        });
    }
    None
}
