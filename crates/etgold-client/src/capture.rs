//! Scripted screenshots and frame benchmarks driven by launch arguments.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, save_to_disk};
use bevy::window::PrimaryWindow;
use etgold_cgame::{GameStateKind, PlayerInfo, Team as CgTeam};
use tracing::{info, warn};

use crate::bridge::{ClientGameSession, net_loop::LiveFrame};
use crate::render::{self, FreeCamController, LoadedMapAssets};
use crate::screenshot::{BenchmarkRecorder, LogoLayoutMeta, ScreenshotMeta, ScreenshotScreen};
use crate::ui::debriefing::{DebriefingState, KillStats, MapVoteEntry};
use crate::ui::ingame_menu::{IngameMenuState, IngamePage};
use crate::ui::menu_backdrop::BackdropLayer;
use crate::ui::vfs_assets::{UiVfsImages, VfsImageSlot};
use crate::ui::wizard::WizardIdentity;
use crate::ui::{
    ChatChannel, ChatEntry, CvarStore, HudViewModel, JoinFlowState, KillFeedEntry, LimboViewModel,
    MapExplorerState, MapMarker, MapMarkerKind, ModCompatibility, PlayerClass, ScoreboardPlayer,
    ScoreboardViewModel, ServerBrowserState, ServerEntry, SpawnPointPin, Team, UiOverlays,
    UiScreen, WizardState,
};

use super::LaunchArgs;

mod scene;
mod synthetic;
mod watch;
pub(crate) use scene::SceneLaunchConfig;
pub(crate) use watch::WatchControlChannel;

/// Internal state machine for `--screenshot <path>` automated frame capture.
#[derive(Resource, Debug, Default)]
struct ScreenshotCaptureState {
    screen_configured: bool,
    frames_after_ready: u32,
    elapsed_after_ready: f64,
    /// Consecutive frames with no render pipelines left compiling.
    idle_frames: u32,
    /// True once pipelines settled and fixed-step presentation stepping started.
    deterministic_stepping_started: bool,
    /// Number of deterministic fixed-step frames rendered since pipelines became idle.
    deterministic_frames: u32,
    captured: bool,
    frames_after_capture: u32,
}

/// Internal state machine for `--benchmark-frames <N>` performance measurement.
#[derive(Resource, Debug)]
struct BenchmarkState {
    recorder: BenchmarkRecorder,
    idle_frames: u32,
    ready: bool,
}

/// Warmup frames skipped before recording `--benchmark-frames` frame times.
const BENCHMARK_WARMUP_FRAMES: u32 = 16;

/// Set by the render world when its pipeline cache has nothing left to compile. Bevy compiles
/// pipelines asynchronously and skips draws until they are ready, so automated screenshots
/// must wait for this instead of a fixed frame count.
#[derive(Resource, Clone, Default)]
struct PipelinesIdle(std::sync::Arc<std::sync::atomic::AtomicBool>);

fn track_pipelines_idle_system(
    cache: Res<bevy::render::render_resource::PipelineCache>,
    idle: Res<PipelinesIdle>,
) {
    idle.0.store(
        cache.waiting_pipelines().next().is_none(),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Minimum frames after the map is ready before capturing.
const SCREENSHOT_MIN_FRAMES: u32 = 16;
/// Consecutive idle-pipeline frames required before capturing.
const SCREENSHOT_IDLE_FRAMES: u32 = 8;
/// Capture anyway after this many frames so a stuck pipeline cannot hang automation.
const SCREENSHOT_MAX_FRAMES: u32 = 1800;

pub(super) fn configure(app: &mut App) {
    let launch = app.world().resource::<LaunchArgs>();
    let track_pipelines_idle = launch.screenshot_path.is_some()
        || launch.benchmark_frames.is_some()
        || launch.scene.is_some()
        || launch.watch;
    let benchmark_frames = launch.benchmark_frames;
    let scene_cfg = launch.scene.clone();
    let watch_mode = launch.watch;
    if let Some(frames) = benchmark_frames {
        app.insert_resource(BenchmarkState {
            recorder: BenchmarkRecorder::new(frames, BENCHMARK_WARMUP_FRAMES),
            idle_frames: 0,
            ready: false,
        });
        // Per-render-pass GPU timestamps for the `Benchmark GPU passes` report line (Vulkan /
        // DX12 only; other backends record nothing). Benchmark runs only: the queries are not
        // free.
        app.add_plugins(bevy::render::diagnostic::RenderDiagnosticsPlugin);
    }
    if let Some(scene_cfg) = scene_cfg {
        app.insert_resource(scene::SceneRunnerState::new(scene_cfg, watch_mode));
    }
    app.init_resource::<ScreenshotCaptureState>();
    app.init_resource::<synthetic::SyntheticSceneState>();
    app.add_systems(
        Update,
        (
            apply_screenshot_screen_system.after(crate::ui::debriefing::update_debriefing_system),
            suppress_world_screenshot_ui_system
                .after(crate::ui::join_flow::sync_join_flow_lifecycle_system)
                .after(apply_screenshot_screen_system),
            screenshot_capture_system
                .after(apply_screenshot_screen_system)
                .after(suppress_world_screenshot_ui_system),
            scene::scene_batch_system
                .after(apply_screenshot_screen_system)
                .after(suppress_world_screenshot_ui_system),
            watch::watch_control_and_poll_system.after(scene::scene_batch_system),
            synthetic::sync_scene_weather_system
                .after(scene::scene_batch_system)
                .after(watch::watch_control_and_poll_system)
                .before(crate::vfx::weather::update_atmosphere_system),
            benchmark_frames_system,
            apply_options_tab_system,
        ),
    );
    app.add_systems(Last, watch::watch_idle_pacing_system);
    app.add_systems(
        PostUpdate,
        (
            synthetic::inject_synthetic_scene_system
                .after(crate::bridge::net_loop::net_frame_system)
                .before(crate::render::weapons::record_fire_hands_system)
                .before(crate::bridge::net_loop::route_cgame_output_system)
                .before(crate::vfx::fragments::spawn_lost_hats_system)
                .before(crate::vfx::fragments::spawn_player_gibs_system)
                .before(crate::bridge::world::sync_live_entities_system)
                .before(crate::vfx::seed_deterministic_hanabi_effects_system),
            apply_launch_camera_system
                .after(crate::bridge::world::sync_live_camera_system)
                .after(crate::bridge::offline::offline_pmove_system)
                .before(render::fog::update_underwater_system)
                .before(TransformSystems::Propagate),
        ),
    );

    let pipelines_idle = PipelinesIdle::default();
    app.insert_resource(pipelines_idle.clone());
    if track_pipelines_idle && let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app.insert_resource(pipelines_idle).add_systems(
            bevy::render::Render,
            track_pipelines_idle_system.in_set(bevy::render::RenderSystems::Cleanup),
        );
    }
}

/// Selects the `--options-tab` page once, so Options (and `--screenshot-screen options`) opens on
/// it, e.g. the Visual Lab sign-off screenshots (`scripts/visual_ab/capture_visual_lab.sh`).
/// With `--map`, entering the map closes overlays, so an Options screenshot keeps Options open.
fn apply_options_tab_system(
    launch: Res<LaunchArgs>,
    mut draft: ResMut<crate::ui::settings::SettingsDraft>,
    mut overlays: ResMut<UiOverlays>,
    mut done: Local<bool>,
) {
    if launch.map.is_some()
        && launch.screenshot_screen == Some(ScreenshotScreen::Options)
        && !overlays.show_settings
    {
        overlays.show_settings = true;
    }
    if *done {
        return;
    }
    *done = true;
    if let Some(tab) = launch.options_tab {
        tab.open_in(&mut draft);
    }
}

#[derive(SystemParam)]
struct ScreenshotUiState<'w> {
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
fn apply_screenshot_screen_system(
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

fn measure_logo_layout(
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

/// Keeps clean 3D world screenshots (`--screenshot` without `--screenshot-screen` and with
/// `cg_draw2D 0`) free of auto-opened Join Flow / Limbo modals and spectator 2D HUD overlays
/// when capturing from a live `etlded` server.
fn suppress_world_screenshot_ui_system(
    launch: Res<LaunchArgs>,
    loaded: Res<LoadedMapAssets>,
    screen: Res<State<UiScreen>>,
    cvars: Res<CvarStore>,
    mut overlays: ResMut<UiOverlays>,
    mut join_flow: ResMut<JoinFlowState>,
    mut ui_cameras: Query<&mut Camera, With<render::occlusion::UiOverlayCamera>>,
) {
    if (launch.screenshot_path.is_none() && launch.scene.is_none())
        || launch.screenshot_screen.is_some()
    {
        return;
    }
    if loaded.bsp.is_none() || *screen.get() != UiScreen::InGame {
        return;
    }
    if cvars.0.get_i32("cg_draw2D").unwrap_or(1) != 0 {
        if launch.scene.is_some() {
            for mut cam in &mut ui_cameras {
                if !cam.is_active {
                    cam.is_active = true;
                }
            }
        }
        return;
    }
    if join_flow.open {
        join_flow.close();
    }
    if overlays.show_join_flow {
        overlays.show_join_flow = false;
    }
    if overlays.show_limbo {
        overlays.show_limbo = false;
    }
    for mut cam in &mut ui_cameras {
        if cam.is_active {
            cam.is_active = false;
        }
    }
}

/// Holds the `--cam-pos` / `--cam-look` viewpoint of a scripted `--screenshot` /
/// `--benchmark-frames` run, or the active shot pose & FOV of a `--scene` batch run.
/// Runs in `PostUpdate` after `sync_live_camera_system` and `offline_pmove_system` (and before
/// fog/sky/transform propagation), only writing when the camera differs, so the requested pose
/// holds identically for both offline `--map` and live `--connect` / `+connect` captures.
fn apply_launch_camera_system(
    launch: Res<LaunchArgs>,
    scene_runner: Option<Res<scene::SceneRunnerState>>,
    mut cameras: Query<(&mut Transform, &mut Projection, &mut FreeCamController), With<Camera3d>>,
) {
    let (view, target_fov_rad) = if let Some(pose) = scene_runner
        .as_deref()
        .and_then(scene::SceneRunnerState::active_pose)
    {
        let fov_rad = pose.fov_deg.map_or_else(
            || render::freecam::DEFAULT_VIEWER_FOV_DEG.to_radians(),
            |fov| etgold_cgame::hor_plus_fov(fov, 4.0, 3.0).1.to_radians(),
        );
        (scene::scene_pose_transform(pose), Some(fov_rad))
    } else {
        if launch.screenshot_path.is_none() && launch.benchmark_frames.is_none() {
            return;
        }
        let Some(pos_et) = launch.cam_pos_et else {
            return;
        };
        (
            render::launch_view_transform(pos_et, launch.cam_look_et),
            None,
        )
    };
    if let Ok((mut tf, mut projection, mut ctrl)) = cameras.single_mut() {
        if *tf != view {
            *tf = view;
            ctrl.sync_angles_from_transform(&view);
        }
        if let Some(fov_rad) = target_fov_rad
            && let Projection::Perspective(perspective) = &*projection
            && (perspective.fov - fov_rad).abs() > 1e-6
            && let Projection::Perspective(perspective) = &mut *projection
        {
            perspective.fov = fov_rad;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn screenshot_capture_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    (time, mut clock): (Res<Time<Real>>, Option<ResMut<render::PresentationClock>>),
    loaded: Res<LoadedMapAssets>,
    live_frame: Option<Res<LiveFrame>>,
    mut state: ResMut<ScreenshotCaptureState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    logos: Query<(&BackdropLayer, &VfsImageSlot, &Node, &Visibility)>,
    ui_images: Res<UiVfsImages>,
    ui_scale: Res<UiScale>,
    mut exit_writer: MessageWriter<AppExit>,
    pipelines_idle: Res<PipelinesIdle>,
) {
    let Some(path) = &launch.screenshot_path else {
        return;
    };

    // A `--connect` / `+connect` launch loads the server's map and streams live snapshots, so
    // wait for both the BSP and the first active live snapshot before counting settle frames.
    let connecting = launch
        .console_lines
        .iter()
        .any(|l| l.trim_start().to_ascii_lowercase().starts_with("connect "));
    let live_ready = !connecting || live_frame.as_deref().is_some_and(|f| f.active);
    let map_ready = ((launch.map.is_none() && !connecting) || loaded.bsp.is_some()) && live_ready;
    if !map_ready {
        if let Some(clock) = clock.as_deref_mut()
            && clock.is_fixed_step()
            && !clock.is_paused()
        {
            clock.set_paused(true);
        }
        return;
    }

    if !state.captured {
        state.frames_after_ready += 1;
        state.elapsed_after_ready += time.delta_secs_f64();
        if pipelines_idle.0.load(std::sync::atomic::Ordering::Relaxed) {
            state.idle_frames += 1;
        } else {
            state.idle_frames = 0;
        }
        let min_frames = launch.screenshot_frames.unwrap_or(SCREENSHOT_MIN_FRAMES);
        let min_delay_secs = launch.screenshot_delay_secs.unwrap_or(0.0);
        let delay_met = state.elapsed_after_ready >= min_delay_secs;
        let is_fixed_step = clock
            .as_deref()
            .is_some_and(render::PresentationClock::is_fixed_step);
        let ready = if is_fixed_step {
            if !state.deterministic_stepping_started {
                if state.idle_frames >= SCREENSHOT_IDLE_FRAMES {
                    if let Some(clock) = clock.as_deref_mut() {
                        clock.reset();
                        clock.set_paused(false);
                    }
                    state.deterministic_stepping_started = true;
                    state.deterministic_frames = 0;
                }
                false
            } else {
                state.deterministic_frames += 1;
                state.deterministic_frames >= min_frames && delay_met
            }
        } else {
            state.frames_after_ready >= min_frames
                && state.idle_frames >= SCREENSHOT_IDLE_FRAMES
                && delay_met
        };
        let max_frames = SCREENSHOT_MAX_FRAMES.max(min_frames.saturating_add(600));
        if ready || (delay_met && state.frames_after_ready >= max_frames) {
            if let Some(clock) = clock.as_deref_mut()
                && clock.is_fixed_step()
            {
                clock.set_paused(true);
            }
            if !ready {
                warn!("render pipelines still compiling; capturing screenshot anyway");
            }
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            let meta_path = launch.screenshot_meta_path.clone().or_else(|| {
                launch
                    .screenshot_screen
                    .is_some()
                    .then(|| path.with_extension("meta.json"))
            });
            if let Some(meta_path) = meta_path {
                let (width, height) = windows
                    .single()
                    .map(|w| (w.physical_width(), w.physical_height()))
                    .unwrap_or((1280, 720));
                let meta = ScreenshotMeta {
                    screen: launch
                        .screenshot_screen
                        .map_or_else(|| "map".to_owned(), |s| s.as_str().to_owned()),
                    width,
                    height,
                    elapsed_secs: state.elapsed_after_ready,
                    frames: state.frames_after_ready,
                    map: loaded.map_name.clone().or_else(|| launch.map.clone()),
                    logo: measure_logo_layout(&logos, &ui_images, ui_scale.0),
                };
                if let Err(err) = meta.write_json(&meta_path) {
                    warn!(path = %meta_path.display(), %err, "Failed to write screenshot metadata");
                }
            }
            info!(path = %path.display(), "Capturing ETGold screenshot");
            commands
                .spawn(Screenshot::primary_window())
                .observe(save_to_disk(path.clone()));
            state.captured = true;
        }
    } else {
        state.frames_after_capture += 1;
        if state.frames_after_capture >= 8 && path.is_file() {
            info!(path = %path.display(), "Screenshot saved cleanly; exiting");
            exit_writer.write(AppExit::Success);
        } else if state.frames_after_capture >= 45 {
            warn!(path = %path.display(), "Timed out waiting for screenshot file; exiting");
            exit_writer.write(AppExit::Success);
        }
    }
}

/// Suffix of the per-pass GPU time diagnostics recorded by Bevy's `RenderDiagnosticsPlugin`.
const GPU_PASS_DIAGNOSTIC_SUFFIX: &str = "/elapsed_gpu";
/// Most render passes listed in the `Benchmark GPU passes` report line.
const GPU_PASS_REPORT_LIMIT: usize = 12;

/// `name=ms` averages of every recorded render pass GPU time in `store`, slowest first
/// (empty when the backend records no GPU timestamps).
fn gpu_pass_report(store: &bevy::diagnostic::DiagnosticsStore) -> String {
    let mut passes: Vec<(&str, f64)> = store
        .iter()
        .filter_map(|diagnostic| {
            let name = diagnostic
                .path()
                .as_str()
                .strip_suffix(GPU_PASS_DIAGNOSTIC_SUFFIX)?;
            let average_ms = diagnostic.average().filter(|ms| ms.is_finite())?;
            Some((name, average_ms))
        })
        .collect();
    passes.sort_by(|a, b| b.1.total_cmp(&a.1));
    passes
        .iter()
        .take(GPU_PASS_REPORT_LIMIT)
        .map(|(name, ms)| format!("{name}={ms:.3}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[allow(clippy::too_many_arguments)]
fn benchmark_frames_system(
    launch: Res<LaunchArgs>,
    time: Res<Time<Real>>,
    loaded: Res<LoadedMapAssets>,
    pipelines_idle: Res<PipelinesIdle>,
    bench: Option<ResMut<BenchmarkState>>,
    mut workload: Option<ResMut<crate::diagnostics::RenderWorkloadStats>>,
    mut phase_telemetry: Option<ResMut<crate::input::FramePhaseTelemetry>>,
    gpu_diagnostics: Option<Res<bevy::diagnostic::DiagnosticsStore>>,
    mut exit_writer: MessageWriter<AppExit>,
) {
    let Some(mut bench) = bench else {
        return;
    };
    if bench.recorder.is_finished() {
        return;
    }

    let needs_map = launch.launches_map_or_demo();
    if needs_map && loaded.bsp.is_none() {
        return;
    }
    if !bench.ready {
        if pipelines_idle.0.load(std::sync::atomic::Ordering::Relaxed) {
            bench.idle_frames += 1;
        } else {
            bench.idle_frames = 0;
        }
        if bench.idle_frames < SCREENSHOT_IDLE_FRAMES {
            return;
        }
        bench.ready = true;
        if let Some(workload) = workload.as_deref_mut() {
            workload.reset_peak();
        }
        if let Some(pt) = phase_telemetry.as_deref_mut() {
            pt.reset_window();
        }
    }

    let delta_ms = time.delta_secs_f64() * 1000.0;
    if let Some(summary) = bench.recorder.record_frame(delta_ms) {
        let preset = launch.preset.cvar_value();
        let map = loaded.map_name.as_deref().or(launch.map.as_deref());
        let demo = launch.console_lines.iter().find_map(|l| {
            let trimmed = l.trim_start();
            trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("demo "))
                .then(|| trimmed[5..].trim())
        });
        info!(
            preset,
            frames = summary.frames,
            p50_fps = format_args!("{:.1}", summary.p50_fps),
            p95_fps = format_args!("{:.1}", summary.p95_fps),
            p99_fps = format_args!("{:.1}", summary.p99_fps),
            p1_low_fps = format_args!("{:.1}", summary.p1_low_fps),
            mean_fps = format_args!("{:.1}", summary.mean_fps),
            min_fps = format_args!("{:.1}", summary.min_fps),
            p50_ms = format_args!("{:.2}", summary.p50_ms),
            p95_ms = format_args!("{:.2}", summary.p95_ms),
            p99_ms = format_args!("{:.2}", summary.p99_ms),
            "Benchmark complete"
        );
        // GPU time per render pass (fill-rate / shader cost, which frame times under a software
        // present path or a CPU-bound scene cannot show), slowest first.
        if let Some(store) = gpu_diagnostics.as_deref() {
            let passes = gpu_pass_report(store);
            if !passes.is_empty() {
                info!(preset, passes = %passes, "Benchmark GPU passes");
            }
        }
        // Draw workload: CPU-culled mesh draws per view kind and queued phase commands.
        if let Some(stats) = workload.as_deref() {
            let (last, peak) = (stats.last, stats.peak);
            info!(
                preset,
                cameras = last.cameras,
                main_view_meshes = last.main_view_meshes,
                secondary_view_meshes = last.secondary_view_meshes,
                shadow_meshes = last.shadow_meshes,
                total_mesh_draws = last.total_mesh_draws(),
                phase_draw_commands = last.phase_draw_commands,
                peak_total_mesh_draws = peak.total_mesh_draws(),
                peak_main_view_meshes = peak.main_view_meshes,
                peak_shadow_meshes = peak.shadow_meshes,
                peak_phase_draw_commands = peak.phase_draw_commands,
                "Benchmark draw workload"
            );
        }
        if let Some(pt) = phase_telemetry.as_deref() {
            let s = pt.summary();
            info!(
                preset,
                samples = s.samples,
                total_ms = format_args!("{:.2}", s.total_ms),
                main_ms = format_args!("{:.2}", s.main_ms),
                pre_ms = format_args!("{:.2}", s.pre_ms),
                update_ms = format_args!("{:.2}", s.update_ms),
                post_ms = format_args!("{:.2}", s.post_ms),
                p_pre_xf = format_args!("{:.2}", s.post_pre_xform_ms),
                p_xf_vis = format_args!("{:.2}", s.post_xform_vis_ms),
                p_post_vis = format_args!("{:.2}", s.post_after_vis_ms),
                gap_ms = format_args!("{:.2}", s.gap_ms),
                render_total_ms = format_args!("{:.2}", s.render_total_ms),
                r_prep_assets_ms = format_args!("{:.2}", s.render_prep_assets_ms),
                r_queue_ms = format_args!("{:.2}", s.render_queue_ms),
                r_prepare_gpu_ms = format_args!("{:.2}", s.render_prepare_gpu_ms),
                r_prep_res_ms = format_args!("{:.2}", s.render_prep_res_ms),
                r_prep_bg_ms = format_args!("{:.2}", s.render_prep_bg_ms),
                r_draw_present_ms = format_args!("{:.2}", s.render_draw_present_ms),
                c3d_pre = format_args!("{:.2}", s.render_c3d_prepass_ms),
                c3d_main = format_args!("{:.2}", s.render_c3d_main_ms),
                c3d_post = format_args!("{:.2}", s.render_c3d_post_ms),
                rg_ren = format_args!("{:.2}", s.render_rg_render_ms),
                rg_sub = format_args!("{:.2}", s.render_rg_submit_ms),
                present = format_args!("{:.2}", s.render_present_ms),
                r_cleanup_ms = format_args!("{:.2}", s.render_cleanup_ms),
                max_total_ms = format_args!("{:.1}", s.max_total_ms),
                max_gap_ms = format_args!("{:.1}", s.max_gap_ms),
                max_render_ms = format_args!("{:.1}", s.max_render_ms),
                "Benchmark phase breakdown"
            );
        }
        if let Some(out_path) = &launch.benchmark_out {
            if let Err(err) = summary.write_json(out_path, preset, map, demo) {
                warn!(path = %out_path.display(), %err, "Failed to write benchmark JSON");
            } else {
                info!(path = %out_path.display(), "Benchmark JSON written");
            }
        }
        exit_writer.write(AppExit::Success);
    }
}
