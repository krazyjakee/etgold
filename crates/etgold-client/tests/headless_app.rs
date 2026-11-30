//! Full-plugin headless Bevy `App` integration test suite for `etgold-client` (#131).
//!
//! Boots the real ETGold client plugin graph (`MinimalPlugins` + `StatesPlugin` + `AssetPlugin` +
//! `InputPlugin` + `TransformPlugin` + `EtCmdPlugin` + `EtConfigPlugin` + `EtProfilePlugin` +
//! `EtInputPlugin` + `EtBridgePlugin` + `EtNetFeaturesPlugin` + `BrowserUiPlugin` +
//! `IngameMenuPlugin` + `ConnectionUiPlugin` + `EtConsoleIoPlugin` + `EtScreenshotPlugin` +
//! `EtCrashPlugin` + `EtDiagnosticsPlugin` (with `EtUpdatePlugin`) + `EtI18nPlugin` +
//! `EtMotdPlugin` + `EtDemoPlaybackPlugin` + `VideoSettingsPlugin` + headless
//! UI/Render/VFX/Audio state systems)
//! without requiring a GPU, windowing server, or audio hardware device.
//!
//! Every test uses a unique isolated temporary `fs_homepath` cleaned up on drop and never touches
//! the developer's home directory.

use std::f32::consts::TAU;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::input::mouse::{MouseButtonInput, MouseMotion};
use bevy::prelude::*;
use bevy::time::TimeUpdateStrategy;
use bevy::window::{CursorGrabMode, CursorOptions, PrimaryWindow, WindowMoved, WindowOccluded};
use bevy_seedling::context::SampleRate;
use bevy_seedling::firewheel::sample_resource::SampleResourceInfo;
use bevy_seedling::prelude::{AudioSample, SamplePlayer};
use etgold_vfs::{Vfs, VfsConfig};

use etgold_client::audio::runtime::{
    clear_sound_cache_on_vfs_change, drive_music, load_map_audio_scripts,
};
use etgold_client::audio::settings::{register_audio_cvars_and_commands, sync_volume_cvars};
use etgold_client::audio::stream::StreamedWav;
use etgold_client::audio::{
    AnnouncerEvent, AnnouncerState, AudioBusEnergyTracker, AudioBusVolumes, AudioMixGains,
    AudioRng, AudioVfs, ChannelSounds, ClearLoopingSoundsEvent, LoopingEntitySounds,
    MENU_MUSIC_TRACK, MusicCommand, MusicPlayer, PendingUiAudio, PlaySoundEvent,
    ScriptSpeakerCommand, ScriptSpeakers, SoundCache, SoundEntityOrigins, SoundScripts,
    SpeakerScriptLoad, VoiceChatEvent, VoiceChatLists, VoiceSpriteTimers,
};
use etgold_client::bridge::{ClientGameSession, EtBridgePlugin};
use etgold_client::cmd::{CmdSystems, CommandBuffer, EtCmdPlugin};
use etgold_client::config::{ConfigState, DEFAULT_GAME, EtConfigPlugin, StartupCommands};
use etgold_client::crash::EtCrashPlugin;
use etgold_client::demo_play::{DemoPhase, DemoPlayback, EtDemoPlaybackPlugin};
use etgold_client::diagnostics::EtDiagnosticsPlugin;
use etgold_client::i18n::EtI18nPlugin;
use etgold_client::input::{
    ConsoleCommandEvent, EtInputPlugin, InputSettings, InputState, KeyBindTable,
};
use etgold_client::logging::EtConsoleIoPlugin;
use etgold_client::motd::EtMotdPlugin;
use etgold_client::net_features::EtNetFeaturesPlugin;
use etgold_client::profile::{
    self, EtProfilePlugin, InitialProfileDraft, ProfileManagerState,
    complete_initial_profile_creation,
};
use etgold_client::render::splash::WaterSplashEvent;
use etgold_client::render::weapons::WeaponAssetCache;
use etgold_client::render::{
    CharacterCache, GlobalFogState, LoadMapRequest, LoadedMapAssets, Q3EnhancedMaterial,
    Q3MaterialAnimations, RenderAntiAliasing, RenderSettings, ShaderRemapEvent, ShaderRemapState,
    SkyPortalState, TextureCache, VisualPreset, animate_characters_system, freecam_movement_system,
    preset_hotkey_system, spawn_freecam_camera, sync_graphics_cvars_system,
};
use etgold_client::screenshot::{EtScreenshotPlugin, ScreenshotRequest};
use etgold_client::ui::browser::{BrowserUiPlugin, MapExplorerState};
use etgold_client::ui::connection::ConnectionUiPlugin;
use etgold_client::ui::console::ConsolePrintEvent;
use etgold_client::ui::hud::update_hud_metrics_system;
use etgold_client::ui::ingame_menu::{
    IngameMenuPlugin, IngameMenuState, ingame_menu_escape_system, release_gameplay_input_system,
};
use etgold_client::ui::settings::{AntiAliasingMode, SettingsDraft, import_etconfig_cfg};
use etgold_client::ui::stats::UiServerCommand;
use etgold_client::ui::video::VideoSettingsPlugin;
use etgold_client::ui::wizard::{LaunchDataDirOverride, init_wizard_scan_system};
use etgold_client::ui::{
    ChatSubmitEvent, ConsoleState, CvarStore, DevToolsState, DownloadOverlayState,
    EtDataPathConfirmedEvent, FireteamViewModel, GraphicsPresetChangedEvent, HudViewModel,
    LimboActionEvent, LimboViewModel, NetGraphHistory, ScoreboardViewModel,
    ServerBrowserActionEvent, ServerBrowserState, UiOverlays, UiScreen, VoteActionEvent,
    WizardState,
};
use etgold_client::vfx::{
    CombatLightPool, DecalKind, DecalPool, GoreSettings, ParticleQualityBudget, SpawnDecalEvent,
    SpawnVfxEvent, VfxQuality, sync_particle_quality_system,
};

// -------------------------------------------------------------------------------------------------
// Isolated test fixtures & shared headless App builder
// -------------------------------------------------------------------------------------------------

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory under `std::env::temp_dir()`, removed on drop.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-headless-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Builds a valid uncompressed 16-bit PCM RIFF/WAVE sine wave buffer.
fn pcm_wav_16bit(sample_rate: u32, channels: u16, frames: usize, hz: f32) -> Vec<u8> {
    let data_len = frames * usize::from(channels) * 2;
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for i in 0..frames {
        let phase = TAU * hz * (i as f32) / (sample_rate as f32);
        let sample = (phase.sin() * 16_000.0) as i16;
        for _ in 0..channels {
            out.extend_from_slice(&sample.to_le_bytes());
        }
    }
    out
}

/// Creates a minimal VFS base directory with maps, `.sps` speaker script, and `.wav` assets.
fn populate_fake_et_base(base: &Path) {
    let etmain = base.join(DEFAULT_GAME);
    std::fs::create_dir_all(etmain.join("maps")).expect("create maps dir");
    std::fs::create_dir_all(etmain.join("sound/maps")).expect("create sound/maps dir");
    std::fs::create_dir_all(etmain.join("sound/music")).expect("create sound/music dir");
    std::fs::create_dir_all(etmain.join("sound/world")).expect("create sound/world dir");

    // Placeholder .bsp entries discovered by MapExplorerState (`list_files("maps", Some("bsp"))`).
    std::fs::write(etmain.join("maps/oasis.bsp"), b"IBSP").expect("write oasis.bsp");
    std::fs::write(etmain.join("maps/goldrush.bsp"), b"IBSP").expect("write goldrush.bsp");

    // `.sps` ambient speaker script for oasis.
    std::fs::write(
        etmain.join("sound/maps/oasis.sps"),
        r#"speakerScript
{
    speakerDef {
        noise "sound/world/wind.wav"
        origin 10 20 30
        looped "on"
        broadcast "global"
        volume 127
    }
}
"#,
    )
    .expect("write oasis.sps");

    // Genuine 22050 Hz PCM WAV tracks for menu music, server music, and map speaker.
    let menu_wav = pcm_wav_16bit(22_050, 1, 2_205, 440.0);
    let battle_wav = pcm_wav_16bit(22_050, 1, 2_205, 330.0);
    let wind_wav = pcm_wav_16bit(22_050, 1, 1_102, 180.0);
    std::fs::write(etmain.join("sound/music/menu_server.wav"), &menu_wav)
        .expect("write menu_server.wav");
    std::fs::write(etmain.join("sound/music/battle.wav"), &battle_wav).expect("write battle.wav");
    std::fs::write(etmain.join("sound/world/wind.wav"), &wind_wav).expect("write wind.wav");
}

/// Mirrors `EtUiPlugin`'s private `sync_gameplay_input_capture_system` for headless runs.
fn headless_sync_gameplay_input_capture(
    screen: Res<State<UiScreen>>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    mut input_state: ResMut<InputState>,
    mut input_settings: ResMut<InputSettings>,
) {
    let gameplay_active = *screen.get() == UiScreen::InGame && !overlays.captures_cursor_or_keys();
    input_state.capture_gameplay_input = gameplay_active;
    input_state.talking = overlays.show_chat_input;
    if cvars.is_changed() {
        input_settings.sync_from_cvars(&cvars.0);
    }
}

/// Builds a headless full-plugin Bevy `App` backed by an isolated temporary `fs_homepath`.
fn build_headless_app(
    home: &Path,
    base_override: Option<&Path>,
    extra_startup: &[&str],
) -> (App, Entity) {
    let mut lines = vec![
        format!("set fs_homepath {}", home.display()),
        // Uncap frame pacing so FramePacingPlugin never sleeps in CI tests.
        "set com_maxfps 0".to_owned(),
        // No MOTD request to the master when a test enters the server browser.
        "set com_motd 0".to_owned(),
    ];
    for &line in extra_startup {
        lines.push(line.to_owned());
    }

    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::state::app::StatesPlugin,
        AssetPlugin::default(),
        bevy::input::InputPlugin,
        bevy::transform::TransformPlugin,
    ));

    app.insert_resource(StartupCommands { lines });
    if let Some(dir) = base_override {
        app.insert_resource(LaunchDataDirOverride(dir.to_path_buf()));
    }

    // Assets required by bridge world sync and headless audio runtime.
    app.init_asset::<Mesh>()
        .init_asset::<StandardMaterial>()
        .init_asset::<Image>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<AudioSample>()
        .add_message::<WindowOccluded>()
        // `WindowPlugin` messages read by `VideoSettingsPlugin`.
        .add_message::<WindowMoved>();

    // UI state, resources, and messages (headless counterpart of EtUiPlugin).
    app.init_state::<UiScreen>()
        .init_resource::<UiOverlays>()
        .init_resource::<CvarStore>()
        .init_resource::<HudViewModel>()
        .init_resource::<LimboViewModel>()
        .init_resource::<ScoreboardViewModel>()
        .init_resource::<FireteamViewModel>()
        .init_resource::<ServerBrowserState>()
        .init_resource::<DownloadOverlayState>()
        .init_resource::<NetGraphHistory>()
        .init_resource::<DevToolsState>()
        .init_resource::<ConsoleState>()
        .init_resource::<SettingsDraft>()
        .init_resource::<WizardState>()
        .add_message::<LimboActionEvent>()
        .add_message::<ServerBrowserActionEvent>()
        .add_message::<VoteActionEvent>()
        .add_message::<ChatSubmitEvent>()
        .add_message::<GraphicsPresetChangedEvent>()
        .add_message::<EtDataPathConfirmedEvent>()
        .add_message::<ConsolePrintEvent>()
        .add_message::<UiServerCommand>()
        .add_message::<ScreenshotRequest>();

    // Render & VFX state resources and messages (headless EtRenderPlugin / EtVfxPlugin).
    app.insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<TextureCache>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<GlobalFogState>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<SkyPortalState>()
        .init_resource::<CharacterCache>()
        .init_resource::<WeaponAssetCache>()
        .init_resource::<VfxQuality>()
        .init_resource::<ParticleQualityBudget>()
        .init_resource::<CombatLightPool>()
        .init_resource::<DecalPool>()
        .init_resource::<GoreSettings>()
        .add_message::<LoadMapRequest>()
        .add_message::<ShaderRemapEvent>()
        .add_message::<WaterSplashEvent>()
        .add_message::<SpawnVfxEvent>()
        .add_message::<SpawnDecalEvent>();

    // Audio runtime resources and messages (headless counterpart of EtAudioPlugin without CPAL).
    app.init_resource::<AudioBusVolumes>()
        .init_resource::<AudioMixGains>()
        .init_resource::<AudioBusEnergyTracker>()
        .init_resource::<SoundCache>()
        .init_resource::<LoopingEntitySounds>()
        .init_resource::<ChannelSounds>()
        .init_resource::<SoundEntityOrigins>()
        .init_resource::<SoundScripts>()
        .init_resource::<ScriptSpeakers>()
        .init_resource::<VoiceChatLists>()
        .init_resource::<VoiceSpriteTimers>()
        .init_resource::<MusicPlayer>()
        .init_resource::<PendingUiAudio>()
        .init_resource::<AnnouncerState>()
        .init_resource::<AudioRng>()
        .add_message::<PlaySoundEvent>()
        .add_message::<ClearLoopingSoundsEvent>()
        .add_message::<MusicCommand>()
        .add_message::<VoiceChatEvent>()
        .add_message::<AnnouncerEvent>()
        .add_message::<SpeakerScriptLoad>()
        .add_message::<ScriptSpeakerCommand>();

    // Real ETGold plugins wired together in one App.
    app.add_plugins((
        EtCmdPlugin,
        EtConfigPlugin,
        EtProfilePlugin,
        EtInputPlugin,
        EtBridgePlugin,
        EtNetFeaturesPlugin,
        BrowserUiPlugin,
        IngameMenuPlugin,
        ConnectionUiPlugin,
    ))
    // The remaining non-GPU production plugins of `main.rs` / `EtUiPlugin` (#259), so `Startup`
    // registration races and cross-plugin flows (`+demo`, `autoscreenshot`, `logfile`,
    // `vid_restart`) run against the real plugin graph.
    .add_plugins((
        EtConsoleIoPlugin,
        EtScreenshotPlugin,
        EtCrashPlugin,
        EtDiagnosticsPlugin,
        EtI18nPlugin,
        EtMotdPlugin,
        EtDemoPlaybackPlugin,
        VideoSettingsPlugin,
    ));

    // Real headless systems from UI, Render, VFX, and Audio.
    app.add_systems(
        Startup,
        (init_wizard_scan_system, register_audio_cvars_and_commands),
    )
    .add_systems(
        Update,
        (
            headless_sync_gameplay_input_capture,
            release_gameplay_input_system
                .after(headless_sync_gameplay_input_capture)
                .after(ingame_menu_escape_system),
            update_hud_metrics_system,
            sync_graphics_cvars_system,
            preset_hotkey_system,
            freecam_movement_system,
            sync_particle_quality_system,
            sync_volume_cvars,
            clear_sound_cache_on_vfs_change,
            load_map_audio_scripts,
            drive_music.after(CmdSystems::Execute),
        ),
    )
    .add_systems(PostUpdate, animate_characters_system);

    let primary_window = app
        .world_mut()
        .spawn((PrimaryWindow, CursorOptions::default()))
        .id();
    (app, primary_window)
}

fn send_key(app: &mut App, key_code: KeyCode, logical_key: Key, pressed: bool) {
    app.world_mut().write_message(KeyboardInput {
        key_code,
        logical_key,
        state: if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        },
        text: None,
        repeat: false,
        window: Entity::PLACEHOLDER,
    });
}

fn step_with_dt(app: &mut App, dt: Duration) {
    *app.world_mut().resource_mut::<TimeUpdateStrategy>() = TimeUpdateStrategy::ManualDuration(dt);
    app.update();
}

// -------------------------------------------------------------------------------------------------
// Scenario 1: Cold Launch & Config/Profile Lifecycle
// -------------------------------------------------------------------------------------------------

#[test]
fn scenario_1_cold_launch_config_and_profile_lifecycle() {
    let home = TempDir::new("scenario1_home");
    let base = TempDir::new("scenario1_base");
    populate_fake_et_base(base.path());
    let game_dir = home.path().join(DEFAULT_GAME);

    {
        let (mut app, _) = build_headless_app(home.path(), Some(base.path()), &[]);
        app.update();

        // Clean cold launch: default `name` is "ETPlayer" and first-run onboarding triggers
        // (starting at the optional HD Textures step when game data is already supplied).
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("name"),
            Some("ETPlayer")
        );
        assert_eq!(
            *app.world().resource::<State<UiScreen>>().get(),
            UiScreen::FirstLaunchWizard,
            "clean fs_homepath must trigger first-run onboarding"
        );
        assert_eq!(
            app.world().resource::<WizardState>().step,
            etgold_client::ui::wizard::OnboardingStep::HdTextures
        );
        assert!(!app.world().resource::<ConfigState>().is_loaded());
        assert!(
            profile::list_profiles(&game_dir).is_empty(),
            "must not silently auto-create a profile before onboarding completes"
        );

        // Complete onboarding as profile "Alpha" and enter MainMenu.
        let draft = InitialProfileDraft {
            player_name: "^2Alpha".to_owned(),
            profile_name: "Alpha".to_owned(),
            profile_name_edited: true,
            sensitivity: 3.25,
            invert_mouse: true,
            error: None,
        };
        {
            let world = app.world_mut();
            world.resource_scope(|world, mut cvars: Mut<CvarStore>| {
                let mut cfg = world.resource_mut::<ConfigState>();
                let created =
                    complete_initial_profile_creation(&draft, &mut cvars.0, Some(&mut cfg))
                        .expect("create initial profile Alpha");
                assert_eq!(created, "Alpha");
            });
            world.resource_mut::<ProfileManagerState>().initial_create = None;
            world
                .resource_mut::<NextState<UiScreen>>()
                .set(UiScreen::MainMenu);
        }

        // Mount VFS via EtDataPathConfirmedEvent and advance until startup configs finish loading.
        app.world_mut()
            .write_message(EtDataPathConfirmedEvent(VfsConfig::new(
                base.path(),
                home.path(),
                DEFAULT_GAME,
            )));
        for _ in 0..8 {
            app.update();
            if app.world().resource::<ConfigState>().is_loaded() {
                break;
            }
        }
        assert!(app.world().resource::<ConfigState>().is_loaded());
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("cl_profile"),
            Some("Alpha")
        );
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("name"),
            Some("^2Alpha")
        );
        assert!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_f32("m_pitch")
                .is_some_and(|p| p < 0.0)
        );

        // Create a second profile "Beta" through the real command buffer (`profile_create`).
        app.world_mut()
            .write_message(ConsoleCommandEvent("profile_create Beta".to_owned()));
        app.update();
        assert_eq!(profile::list_profiles(&game_dir), vec!["Alpha", "Beta"]);

        // Switch live to "Beta", customize its cvars, and let configs finish.
        {
            let world = app.world_mut();
            world.resource_scope(|world, mut cfg: Mut<ConfigState>| {
                world.resource_scope(|world, mut cvars: Mut<CvarStore>| {
                    world.resource_scope(|world, mut binds: Mut<KeyBindTable>| {
                        let mut buf = world.resource_mut::<CommandBuffer>();
                        let switched = cfg
                            .switch_profile("Beta", &mut cvars.0, &mut binds, &mut buf)
                            .expect("switch to Beta");
                        assert_eq!(switched, "Beta");
                    });
                });
            });
        }
        for _ in 0..6 {
            app.update();
            if app.world().resource::<ConfigState>().is_loaded() {
                break;
            }
        }
        app.world_mut().write_message(ConsoleCommandEvent(
            "seta name \"Bravo\"; seta cg_fov 105".to_owned(),
        ));
        app.update();

        // Switch back to "Alpha" (saving Beta's config) and verify Alpha kept "^2Alpha".
        {
            let world = app.world_mut();
            world.resource_scope(|world, mut cfg: Mut<ConfigState>| {
                world.resource_scope(|world, mut cvars: Mut<CvarStore>| {
                    world.resource_scope(|world, mut binds: Mut<KeyBindTable>| {
                        let mut buf = world.resource_mut::<CommandBuffer>();
                        cfg.switch_profile("Alpha", &mut cvars.0, &mut binds, &mut buf)
                            .expect("switch back to Alpha");
                    });
                });
            });
        }
        for _ in 0..6 {
            app.update();
            if app.world().resource::<ConfigState>().is_loaded() {
                break;
            }
        }
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("name"),
            Some("^2Alpha")
        );

        // Rename inactive "Beta" -> "Gamma", then delete active "Alpha" (live fallback to "Gamma").
        {
            let world = app.world_mut();
            world.resource_scope(|world, mut cfg: Mut<ConfigState>| {
                world.resource_scope(|world, mut cvars: Mut<CvarStore>| {
                    world.resource_scope(|world, mut binds: Mut<KeyBindTable>| {
                        let renamed = cfg
                            .rename_profile("Beta", "Gamma", &mut cvars.0, &binds)
                            .expect("rename Beta -> Gamma");
                        assert_eq!(renamed, "Gamma");

                        let mut buf = world.resource_mut::<CommandBuffer>();
                        let (deleted, switched_to) = cfg
                            .delete_profile("Alpha", &mut cvars.0, &mut binds, &mut buf)
                            .expect("delete active Alpha");
                        assert_eq!(deleted, "Alpha");
                        assert_eq!(switched_to.as_deref(), Some("Gamma"));
                    });
                });
            });
        }
        for _ in 0..6 {
            app.update();
            if app.world().resource::<ConfigState>().is_loaded() {
                break;
            }
        }
        assert_eq!(profile::list_profiles(&game_dir), vec!["Gamma"]);
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("name"),
            Some("Bravo")
        );
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_i32("cg_fov"),
            Some(105)
        );

        // Clean shutdown flushes config and removes profile.pid.
        app.world_mut().write_message(AppExit::Success);
        app.update();
    }

    // Simulated restart: fresh App against the SAME isolated fs_homepath.
    {
        let (mut app, _) = build_headless_app(home.path(), Some(base.path()), &[]);
        app.update();

        assert!(
            !app.world()
                .resource::<ProfileManagerState>()
                .is_initial_create_open(),
            "existing profile must skip initial profile prompt on restart"
        );
        assert!(
            !app.world()
                .resource::<ConfigState>()
                .is_awaiting_initial_profile()
        );

        app.world_mut()
            .write_message(EtDataPathConfirmedEvent(VfsConfig::new(
                base.path(),
                home.path(),
                DEFAULT_GAME,
            )));
        for _ in 0..8 {
            app.update();
            if app.world().resource::<ConfigState>().is_loaded() {
                break;
            }
        }
        assert!(app.world().resource::<ConfigState>().is_loaded());
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("cl_profile"),
            Some("Gamma")
        );
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_str("name"),
            Some("Bravo")
        );
        assert_eq!(
            app.world().resource::<CvarStore>().0.get_i32("cg_fov"),
            Some(105)
        );

        app.world_mut().write_message(AppExit::Success);
        app.update();
    }
}

// -------------------------------------------------------------------------------------------------
// Scenario 2: Main Menu -> Explore Map -> InGame Flow & FreeCam / Esc Cursor Isolation
// -------------------------------------------------------------------------------------------------

#[derive(Resource, Default)]
struct RecordedMapLoads(Vec<String>);

#[derive(Resource, Default)]
struct TriggerSelectMap(bool);

fn record_map_loads_system(
    mut reader: MessageReader<LoadMapRequest>,
    mut out: ResMut<RecordedMapLoads>,
) {
    for req in reader.read() {
        out.0.push(req.map_name.clone());
    }
}

fn trigger_map_explorer_load_system(
    mut trigger: ResMut<TriggerSelectMap>,
    mut explorer: ResMut<MapExplorerState>,
    mut load_map: MessageWriter<LoadMapRequest>,
    mut next_screen: ResMut<NextState<UiScreen>>,
) {
    if trigger.0 {
        trigger.0 = false;
        let loaded = explorer.load_selected(&mut load_map, &mut next_screen);
        assert!(loaded, "MapExplorerState::load_selected must succeed");
    }
}

#[test]
fn scenario_2_main_menu_explore_map_ingame_and_freecam_isolation() {
    let home = TempDir::new("scenario2_home");
    let base = TempDir::new("scenario2_base");
    populate_fake_et_base(base.path());
    profile::create_profile(&home.path().join(DEFAULT_GAME), "Tester").expect("create profile");

    let (mut app, primary_window) =
        build_headless_app(home.path(), Some(base.path()), &["set cl_profile Tester"]);
    app.init_resource::<RecordedMapLoads>()
        .init_resource::<TriggerSelectMap>()
        .add_systems(
            Update,
            (
                trigger_map_explorer_load_system.before(load_map_audio_scripts),
                record_map_loads_system.after(trigger_map_explorer_load_system),
            ),
        );

    // Spawn a real FreeCam camera.
    let initial_tf = Transform::from_xyz(0.0, 64.0, 128.0).looking_at(Vec3::ZERO, Vec3::Y);
    let cam = {
        let settings = app.world().resource::<RenderSettings>().clone();
        let mut commands = app.world_mut().commands();
        let entity = spawn_freecam_camera(&mut commands, initial_tf, &settings);
        app.world_mut().flush();
        entity
    };

    // Mount VFS on MainMenu.
    app.world_mut()
        .write_message(EtDataPathConfirmedEvent(VfsConfig::new(
            base.path(),
            home.path(),
            DEFAULT_GAME,
        )));
    app.update();
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::MainMenu
    );

    // While in MainMenu, freecam must ignore WASD, right-click, and mouse look.
    let menu_tf = *app.world().get::<Transform>(cam).expect("camera transform");
    send_key(&mut app, KeyCode::KeyW, Key::Character("w".into()), true);
    app.world_mut().write_message(MouseButtonInput {
        button: MouseButton::Right,
        state: ButtonState::Pressed,
        window: Entity::PLACEHOLDER,
    });
    app.world_mut().write_message(MouseMotion {
        delta: Vec2::new(40.0, -15.0),
    });
    step_with_dt(&mut app, Duration::from_millis(50));
    assert_eq!(
        *app.world().get::<Transform>(cam).expect("camera transform"),
        menu_tf,
        "freecam must ignore WASD/right-click/mouselook in MainMenu"
    );
    send_key(&mut app, KeyCode::KeyW, Key::Character("w".into()), false);
    app.world_mut().write_message(MouseButtonInput {
        button: MouseButton::Right,
        state: ButtonState::Released,
        window: Entity::PLACEHOLDER,
    });
    app.update();

    // Open Explore Map picker, scan mounted VFS, and verify maps populate with "oasis" selected.
    {
        let vfs = app.world().resource::<ClientGameSession>().vfs.clone();
        let mut explorer = app.world_mut().resource_mut::<MapExplorerState>();
        explorer.open_modal();
        explorer.scan_if_needed(vfs.as_ref());
        assert!(explorer.open);
        assert!(explorer.maps.iter().any(|m| m == "oasis"));
        assert!(explorer.maps.iter().any(|m| m == "goldrush"));
        assert_eq!(explorer.selected_map.as_deref(), Some("oasis"));
    }

    // Selecting a map emits LoadMapRequest, loads `.sps` speakers, and transitions to InGame.
    app.world_mut().resource_mut::<TriggerSelectMap>().0 = true;
    app.update();
    app.update();
    assert_eq!(app.world().resource::<RecordedMapLoads>().0, vec!["oasis"]);
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::InGame
    );
    assert!(
        !app.world().resource::<ScriptSpeakers>().speakers.is_empty(),
        "selecting oasis must load sound/maps/oasis.sps speakers"
    );
    assert!(app.world().resource::<InputState>().capture_gameplay_input);
    {
        let cursor = app
            .world()
            .get::<CursorOptions>(primary_window)
            .expect("primary window cursor");
        assert_eq!(cursor.grab_mode, CursorGrabMode::Locked);
        assert!(!cursor.visible);
    }

    // InGame with no menus open: freecam responds to WASD + mouse look.
    let before_move = *app.world().get::<Transform>(cam).expect("camera transform");
    send_key(&mut app, KeyCode::KeyW, Key::Character("w".into()), true);
    app.world_mut().write_message(MouseMotion {
        delta: Vec2::new(25.0, 0.0),
    });
    step_with_dt(&mut app, Duration::from_millis(50));
    let after_move = *app.world().get::<Transform>(cam).expect("camera transform");
    assert!(
        before_move.translation.distance(after_move.translation) > 1.0,
        "freecam must move on W in InGame"
    );
    assert_ne!(
        before_move.rotation, after_move.rotation,
        "freecam must rotate on MouseMotion in InGame"
    );
    send_key(&mut app, KeyCode::KeyW, Key::Character("w".into()), false);
    app.update();

    // Pressing Esc opens IngameMenu and immediately releases cursor capture.
    send_key(&mut app, KeyCode::Escape, Key::Escape, true);
    app.update();
    send_key(&mut app, KeyCode::Escape, Key::Escape, false);
    assert!(app.world().resource::<IngameMenuState>().open);
    assert!(!app.world().resource::<InputState>().capture_gameplay_input);
    {
        let cursor = app
            .world()
            .get::<CursorOptions>(primary_window)
            .expect("primary window cursor");
        assert_eq!(cursor.grab_mode, CursorGrabMode::None);
        assert!(cursor.visible);
    }

    // While Esc menu is open, freecam must ignore WASD/right-click/MouseMotion.
    let paused_tf = *app.world().get::<Transform>(cam).expect("camera transform");
    send_key(&mut app, KeyCode::KeyW, Key::Character("w".into()), true);
    app.world_mut().write_message(MouseButtonInput {
        button: MouseButton::Right,
        state: ButtonState::Pressed,
        window: Entity::PLACEHOLDER,
    });
    app.world_mut().write_message(MouseMotion {
        delta: Vec2::new(30.0, 10.0),
    });
    step_with_dt(&mut app, Duration::from_millis(50));
    assert_eq!(
        *app.world().get::<Transform>(cam).expect("camera transform"),
        paused_tf,
        "freecam must ignore input while Esc menu is open"
    );

    // Close Esc menu, open Console overlay, and verify freecam STILL ignores WASD/mouse.
    app.world_mut().resource_mut::<IngameMenuState>().close();
    app.world_mut().resource_mut::<UiOverlays>().show_console = true;
    app.world_mut().write_message(MouseMotion {
        delta: Vec2::new(-30.0, 15.0),
    });
    step_with_dt(&mut app, Duration::from_millis(50));
    assert_eq!(
        *app.world().get::<Transform>(cam).expect("camera transform"),
        paused_tf,
        "freecam must ignore input while Console overlay is open"
    );
}

// -------------------------------------------------------------------------------------------------
// Scenario 3: Server Browser Auto-Refresh & Connection Lifecycle
// -------------------------------------------------------------------------------------------------

#[derive(Resource, Default)]
struct RecordedBrowserActions(Vec<ServerBrowserActionEvent>);

#[derive(Resource, Default)]
struct RecordedMusicCommands(Vec<MusicCommand>);

fn record_browser_actions_system(
    mut reader: MessageReader<ServerBrowserActionEvent>,
    mut out: ResMut<RecordedBrowserActions>,
) {
    for ev in reader.read() {
        out.0.push(ev.clone());
    }
}

fn record_music_commands_system(
    mut reader: MessageReader<MusicCommand>,
    mut out: ResMut<RecordedMusicCommands>,
) {
    for cmd in reader.read() {
        out.0.push(cmd.clone());
    }
}

#[test]
fn scenario_3_server_browser_auto_refresh_and_disconnect_cleanup() {
    let home = TempDir::new("scenario3_home");
    let base = TempDir::new("scenario3_base");
    populate_fake_et_base(base.path());
    profile::create_profile(&home.path().join(DEFAULT_GAME), "Tester").expect("create profile");

    let (mut app, _) =
        build_headless_app(home.path(), Some(base.path()), &["set cl_profile Tester"]);
    app.init_resource::<RecordedBrowserActions>()
        .init_resource::<RecordedMusicCommands>()
        .add_systems(
            Update,
            (record_browser_actions_system, record_music_commands_system),
        );

    // Mount VFS + sample rate so music and .sps speakers run.
    let out_rate = NonZeroU32::new(48_000).expect("non-zero rate");
    app.insert_resource(SampleRate::new(out_rate));
    app.world_mut()
        .write_message(EtDataPathConfirmedEvent(VfsConfig::new(
            base.path(),
            home.path(),
            DEFAULT_GAME,
        )));
    app.update();

    // Entering UiScreen::ServerBrowser auto-emits ServerBrowserActionEvent::RefreshMasterList.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::ServerBrowser);
    app.update();
    app.update();
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::ServerBrowser
    );
    assert!(
        app.world()
            .resource::<RecordedBrowserActions>()
            .0
            .iter()
            .any(|ev| matches!(ev, ServerBrowserActionEvent::RefreshMasterList)),
        "entering ServerBrowser must auto-emit RefreshMasterList"
    );

    // Enter InGame with map `.sps` speakers and server music running.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app.world_mut().write_message(LoadMapRequest::new("oasis"));
    app.world_mut().write_message(MusicCommand::Start {
        intro: "sound/music/battle.wav".to_owned(),
        loop_track: "sound/music/battle.wav".to_owned(),
        fade_in_ms: 0,
    });
    app.update();
    assert!(
        !app.world().resource::<ScriptSpeakers>().speakers.is_empty(),
        "expected active .sps speakers before disconnect"
    );
    assert_eq!(
        app.world()
            .resource::<MusicPlayer>()
            .state
            .current
            .as_deref(),
        Some("sound/music/battle.wav")
    );

    // Disconnect clears ScriptSpeakers, emits MusicCommand::Stop, and returns to MainMenu.
    app.world_mut()
        .resource_mut::<RecordedMusicCommands>()
        .0
        .clear();
    app.world_mut()
        .write_message(ConsoleCommandEvent("disconnect".to_owned()));
    app.update();
    app.update();

    assert!(
        app.world().resource::<ScriptSpeakers>().speakers.is_empty(),
        "disconnect must clear ScriptSpeakers"
    );
    assert!(
        app.world()
            .resource::<RecordedMusicCommands>()
            .0
            .iter()
            .any(|cmd| matches!(cmd, MusicCommand::Stop { .. })),
        "disconnect must emit MusicCommand::Stop for server music"
    );
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::MainMenu
    );
}

// -------------------------------------------------------------------------------------------------
// Scenario 4: Options Two-Way Cvar Sync & Live Engine Subsystem Mutation
// -------------------------------------------------------------------------------------------------

#[test]
fn scenario_4_options_two_way_cvar_sync_and_live_mutation() {
    let home = TempDir::new("scenario4_home");
    let base = TempDir::new("scenario4_base");
    populate_fake_et_base(base.path());
    profile::create_profile(&home.path().join(DEFAULT_GAME), "Tester").expect("create profile");

    let (mut app, _) =
        build_headless_app(home.path(), Some(base.path()), &["set cl_profile Tester"]);
    app.update();

    // 1. Apply settings via etconfig.cfg import (simulating config load) + console command.
    let cfg = r#"
seta cg_fov "108"
seta r_shadowQuality "3"
seta r_ssao "0"
seta r_bloomIntensity "0.65"
seta r_antialiasing "fxaa"
seta r_waterQuality "0"
seta r_particleQuality "3"
seta s_volume "0.40"
seta s_musicvolume "0.25"
seta m_pitch "-0.022"
seta cg_hudScale "1.45"
"#;
    {
        let world = app.world_mut();
        world.resource_scope(|world, mut cvars: Mut<CvarStore>| {
            let mut binds = world.resource_mut::<KeyBindTable>();
            let report = import_etconfig_cfg(cfg, &mut cvars.0, &mut binds);
            assert!(report.imported_cvars >= 10);
        });
    }
    app.update();

    // 2. Options state (`SettingsDraft`) reflects imported/console cvars accurately.
    {
        let reg = app.world().resource::<CvarStore>().0.clone();
        let mut draft = app.world_mut().resource_mut::<SettingsDraft>();
        draft.sync_from_cvars(&reg);
        assert_eq!(draft.fov_deg, 108);
        assert_eq!(draft.shadow_quality, 3);
        assert!(!draft.ssao_enabled);
        assert!((draft.bloom_intensity - 0.65).abs() < 1e-3);
        assert_eq!(draft.anti_aliasing, AntiAliasingMode::Fxaa);
        assert_eq!(draft.water_quality, 0);
        assert_eq!(draft.particle_quality, 3);
        assert!((draft.master_volume - 0.40).abs() < 1e-2);
        assert!((draft.music_volume - 0.25).abs() < 1e-2);
    }

    // 3. Editing a single setting never clobbers unrelated cvars.
    {
        let world = app.world_mut();
        world.resource_scope(|world, mut draft: Mut<SettingsDraft>| {
            let mut cvars = world.resource_mut::<CvarStore>();
            draft.set_bloom_intensity(0.15, &mut cvars.0);
        });
    }
    app.update();
    {
        let reg = &app.world().resource::<CvarStore>().0;
        assert!((reg.get_f32("r_bloomIntensity").unwrap() - 0.15).abs() < 1e-3);
        assert_eq!(reg.get_i32("cg_fov"), Some(108));
        assert_eq!(reg.get_i32("r_shadowQuality"), Some(3));
        assert_eq!(reg.get_bool("r_ssao"), Some(false));
        assert_eq!(reg.get_str("r_antialiasing"), Some("fxaa"));
        assert_eq!(reg.get_i32("r_waterQuality"), Some(0));
        assert_eq!(reg.get_i32("r_particleQuality"), Some(3));
        assert!((reg.get_f32("m_pitch").unwrap() + 0.022).abs() < 1e-5);
        assert!((reg.get_f32("cg_hudScale").unwrap() - 1.45).abs() < 1e-3);
    }

    // 4. Live engine subsystems reflect Graphics, Audio, Controls, and HUD cvars.
    let render = app.world().resource::<RenderSettings>().clone();
    assert!(
        matches!(render.overrides.shadow_quality, None | Some(3)),
        "expected shadow quality 3 (default or explicit override), got {:?}",
        render.overrides.shadow_quality
    );
    assert!(!render.overrides.ssao.unwrap_or(false));
    assert!((render.overrides.bloom_intensity.unwrap() - 0.15).abs() < 1e-3);
    assert!(
        matches!(
            render.overrides.anti_aliasing,
            None | Some(RenderAntiAliasing::Fxaa)
        ),
        "expected FXAA (default or explicit override), got {:?}",
        render.overrides.anti_aliasing
    );
    assert_eq!(render.overrides.water_quality, Some(0));
    let profile = render.profile();
    assert!(profile.directional_shadows);
    // `r_shadowQuality 3` = Ultra shadows: 3 x 2048px cascades over 3072 units (#213).
    assert_eq!(profile.shadow_map_size, 2048);
    assert_eq!(profile.cascade_count, 3);
    assert!(profile.ssao_quality.is_none());
    assert!(profile.fxaa_enabled);
    assert!((profile.water_quality - 0.0).abs() < 1e-5);

    assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Ultra);
    assert_eq!(app.world().resource::<ParticleQualityBudget>().level, 3);

    let audio = *app.world().resource::<AudioBusVolumes>();
    assert!((audio.master - 0.40).abs() < 1e-2);
    assert!((audio.music - 0.25).abs() < 1e-2);

    assert!(
        app.world().resource::<InputSettings>().invert_y,
        "negative m_pitch must enable InputSettings::invert_y"
    );
    assert!(
        (app.world().resource::<HudViewModel>().hud_scale - 1.45).abs() < 1e-3,
        "cg_hudScale must mutate live HudViewModel::hud_scale"
    );

    // Console edit flips m_pitch positive and lowers r_particleQuality to 0 -> live sync reacts.
    app.world_mut().write_message(ConsoleCommandEvent(
        "set m_pitch 0.022; set r_particleQuality 0".to_owned(),
    ));
    app.update();
    app.update();
    assert!(!app.world().resource::<InputSettings>().invert_y);
    assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Classic);
    assert_eq!(app.world().resource::<ParticleQualityBudget>().level, 0);
}

// -------------------------------------------------------------------------------------------------
// Scenario 5: Input & Hotkey Isolation
// -------------------------------------------------------------------------------------------------

#[derive(Resource, Default)]
struct RecordedConsoleCommands(Vec<String>);

fn record_console_commands_system(
    mut reader: MessageReader<ConsoleCommandEvent>,
    mut out: ResMut<RecordedConsoleCommands>,
) {
    for ev in reader.read() {
        out.0.push(ev.0.clone());
    }
}

#[test]
fn scenario_5_input_and_hotkey_isolation() {
    let home = TempDir::new("scenario5_home");
    let base = TempDir::new("scenario5_base");
    populate_fake_et_base(base.path());
    profile::create_profile(&home.path().join(DEFAULT_GAME), "Tester").expect("create profile");

    let (mut app, _) =
        build_headless_app(home.path(), Some(base.path()), &["set cl_profile Tester"]);
    app.init_resource::<RecordedConsoleCommands>().add_systems(
        Update,
        record_console_commands_system.after(CmdSystems::Execute),
    );

    // Run Startup first so `init_wizard_scan_system` settles before entering InGame.
    app.update();

    // Enter InGame so gameplay keybinds are active.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app.update();
    assert!(app.world().resource::<InputState>().capture_gameplay_input);
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::EtGold
    );

    // Pressing F1 / F2 / F3 executes bound ET commands and NEVER alters RenderSettings.preset.
    for (code, logical, expected_cmd) in [
        (KeyCode::F1, Key::F1, "vote yes"),
        (KeyCode::F2, Key::F2, "vote no"),
        (KeyCode::F3, Key::F3, "ready"),
    ] {
        app.world_mut()
            .resource_mut::<RecordedConsoleCommands>()
            .0
            .clear();
        send_key(&mut app, code, logical.clone(), true);
        app.update();
        send_key(&mut app, code, logical, false);
        app.update();

        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::EtGold,
            "pressing {code:?} must never hijack RenderSettings.preset"
        );
        assert!(
            app.world()
                .resource::<RecordedConsoleCommands>()
                .0
                .iter()
                .any(|c| c.eq_ignore_ascii_case(expected_cmd)),
            "pressing {code:?} must dispatch bound command {expected_cmd:?}, got {:?}",
            app.world().resource::<RecordedConsoleCommands>().0
        );
    }

    // VoteActionEvent dispatches ConsoleCommandEvent("vote yes" / "vote no").
    app.world_mut()
        .resource_mut::<RecordedConsoleCommands>()
        .0
        .clear();
    app.world_mut().write_message(VoteActionEvent::Yes);
    app.world_mut().write_message(VoteActionEvent::No);
    app.update();
    let cmds = &app.world().resource::<RecordedConsoleCommands>().0;
    assert!(cmds.iter().any(|c| c == "vote yes"), "got {cmds:?}");
    assert!(cmds.iter().any(|c| c == "vote no"), "got {cmds:?}");
}

// -------------------------------------------------------------------------------------------------
// Scenario 6: Audio Runtime Sanity
// -------------------------------------------------------------------------------------------------

#[test]
fn scenario_6_audio_runtime_sanity() {
    let home = TempDir::new("scenario6_home");
    let base = TempDir::new("scenario6_base");
    populate_fake_et_base(base.path());
    profile::create_profile(&home.path().join(DEFAULT_GAME), "Tester").expect("create profile");

    let (mut app, _) =
        build_headless_app(home.path(), Some(base.path()), &["set cl_profile Tester"]);

    // Mount AudioVfs BEFORE SampleRate is ready: menu music waits instead of guessing a rate.
    let vfs1 = Arc::new(
        Vfs::mount(VfsConfig::new(base.path(), home.path(), DEFAULT_GAME)).expect("mount vfs1"),
    );
    app.insert_resource(AudioVfs::new(Arc::clone(&vfs1)));
    app.update();
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::MainMenu
    );
    assert_eq!(
        app.world().resource::<Assets<AudioSample>>().len(),
        0,
        "menu music must wait until SampleRate is ready"
    );

    // Once SampleRate arrives, MainMenu starts `sound/music/menu_server.wav` at that exact rate.
    let out_rate = NonZeroU32::new(48_000).expect("48kHz");
    app.insert_resource(SampleRate::new(out_rate));
    app.update();

    assert_eq!(
        app.world()
            .resource::<MusicPlayer>()
            .state
            .current
            .as_deref(),
        Some(MENU_MUSIC_TRACK)
    );
    {
        let mut q = app.world_mut().query::<&SamplePlayer>();
        assert_eq!(
            q.iter(app.world()).count(),
            1,
            "expected one active SamplePlayer entity for menu music"
        );
    }
    {
        let assets = app.world().resource::<Assets<AudioSample>>();
        assert_eq!(assets.len(), 1);
        let (_, sample) = assets.iter().next().expect("menu music AudioSample");
        assert_eq!(sample.original_sample_rate(), out_rate);
        assert_eq!(sample.get().sample_rate(), Some(out_rate));
    }

    // Direct StreamedWav sanity: 22050 Hz source resampled to 44100 Hz reports 44100 Hz everywhere.
    let wav_22k = Arc::<[u8]>::from(pcm_wav_16bit(22_050, 1, 2_205, 440.0));
    let rate_44k = NonZeroU32::new(44_100).expect("44.1kHz");
    let streamed = StreamedWav::new(wav_22k, rate_44k).expect("parse 22kHz WAV");
    assert_eq!(streamed.info().sample_rate, 22_050);
    assert_eq!(streamed.sample_rate(), Some(rate_44k));
    let sample_44k = AudioSample::new(streamed, rate_44k);
    assert_eq!(sample_44k.original_sample_rate(), rate_44k);
    assert_eq!(sample_44k.get().sample_rate(), Some(rate_44k));

    // SoundCache clears automatically when AudioVfs changes (mod / fs_game remount).
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/world/wind.wav", Handle::default());
        assert_eq!(cache.loaded_count(), 1);
    }
    let vfs2 = Arc::new(
        Vfs::mount(VfsConfig::new(base.path(), home.path(), DEFAULT_GAME)).expect("mount vfs2"),
    );
    app.insert_resource(AudioVfs::new(vfs2));
    app.update();
    assert_eq!(
        app.world().resource::<SoundCache>().loaded_count(),
        0,
        "SoundCache must clear when AudioVfs is replaced"
    );
}

#[test]
fn release_onboarding_eula_download_verify_and_brand_polish_end_to_end() {
    use etgold_client::i18n;
    use etgold_client::ui::asset_downloader::{
        OfficialAssetDownloader, OfficialPakSpec, is_eula_accepted, record_eula_accepted,
    };
    use etgold_client::ui::brand::{
        EMBLEM_PNG, STARTUP_CLEAR_COLOR, WINDOW_APP_ID, WINDOW_ICON_PNG, decode_png_rgba,
        primary_window_resize_constraints,
    };
    use etgold_client::ui::wizard::{OnboardingStep, WizardIdentity, complete_onboarding};
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    fn build_minimal_zip_pk3(entry_name: &str, contents: &[u8]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            zw.start_file(entry_name, zip::write::SimpleFileOptions::default())
                .expect("start zip entry");
            zw.write_all(contents).expect("write zip entry");
            zw.finish().expect("finish zip");
        }
        cursor.into_inner()
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    // 1. Verify brand assets, dark ClearColor, and window constraints (#138).
    assert_eq!(WINDOW_APP_ID, "etgold");
    let c = primary_window_resize_constraints();
    assert!(c.min_width >= 800.0 && c.min_height >= 600.0);
    let clear = STARTUP_CLEAR_COLOR.to_srgba();
    assert!(clear.red < 0.15 && clear.green < 0.15 && clear.blue < 0.15);
    assert_eq!(
        decode_png_rgba(WINDOW_ICON_PNG).map(|(_, w, h)| (w, h)),
        Some((64, 64))
    );
    assert_eq!(
        decode_png_rgba(EMBLEM_PNG).map(|(_, w, h)| (w, h)),
        Some((256, 256))
    );

    // 2. Verify built-in i18n language selector only advertises real catalogs (#141).
    let langs = i18n::available_languages(None);
    assert!(langs.iter().any(|l| l == "en"));
    for lang in &langs {
        assert!(!i18n::language_name(lang).is_empty());
        if lang != "en" {
            let cat = i18n::load_catalog(lang, |_| None).expect("bundled catalog loads");
            assert!(!cat.is_empty(), "catalog for {lang} should not be empty");
        }
    }

    // 3. Full-plugin headless onboarding: EULA -> mock-HTTP PK3 download -> SHA-256 verify
    //    -> atomic install -> complete_onboarding -> VFS mounted -> MainMenu (#135).
    let home = TempDir::new("onboarding_e2e");
    assert!(!is_eula_accepted(home.path()));
    record_eula_accepted(home.path()).expect("record eula acceptance");
    assert!(is_eula_accepted(home.path()));

    let pk0 = build_minimal_zip_pk3("maps/oasis.bsp", b"IBSP");
    let pk1 = build_minimal_zip_pk3("scripts/test1.txt", b"ok1");
    let pk2 = build_minimal_zip_pk3("scripts/test2.txt", b"ok2");
    let specs = vec![
        OfficialPakSpec {
            filename: "pak0.pk3".to_owned(),
            expected_bytes: pk0.len() as u64,
            sha256_hex: sha256_hex(&pk0),
        },
        OfficialPakSpec {
            filename: "pak1.pk3".to_owned(),
            expected_bytes: pk1.len() as u64,
            sha256_hex: sha256_hex(&pk1),
        },
        OfficialPakSpec {
            filename: "pak2.pk3".to_owned(),
            expected_bytes: pk2.len() as u64,
            sha256_hex: sha256_hex(&pk2),
        },
    ];
    let files = [
        ("pak0.pk3".to_owned(), pk0),
        ("pak1.pk3".to_owned(), pk1),
        ("pak2.pk3".to_owned(), pk2),
    ];

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock mirror");
    let addr = listener.local_addr().expect("local addr");
    let _server = std::thread::spawn(move || {
        for _ in 0..files.len() {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            let _ = reader.read_line(&mut req_line);
            let path = req_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .trim_start_matches('/')
                .to_owned();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                    break;
                }
            }
            if let Some((_, body)) = files.iter().find(|(n, _)| n == &path) {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(body);
            }
        }
    });

    let (mut app, _) = build_headless_app(home.path(), None, &[]);
    {
        let mut wizard = app.world_mut().resource_mut::<WizardState>();
        wizard.eula_checked = true;
        wizard.step = OnboardingStep::DownloadAssets;
        wizard.downloader = Some(OfficialAssetDownloader::start_with_specs(
            home.path().to_path_buf(),
            vec![format!("http://{addr}")],
            specs,
        ));
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut downloaded = false;
    while Instant::now() < deadline {
        if app
            .world_mut()
            .resource_mut::<WizardState>()
            .poll_download()
        {
            downloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(downloaded, "mock official PK3 download should complete");
    assert_eq!(
        app.world().resource::<WizardState>().step,
        OnboardingStep::HdTextures
    );

    // Complete onboarding through the real helper and verify live VFS mount + MainMenu.
    let home_owned = home.path().to_path_buf();
    app.add_systems(
        Update,
        move |wizard: Res<WizardState>,
              mut cvars: ResMut<CvarStore>,
              mut confirmed: MessageWriter<EtDataPathConfirmedEvent>,
              mut next: ResMut<NextState<UiScreen>>,
              mut ran: Local<bool>| {
            if *ran {
                return;
            }
            *ran = true;
            let mut w = WizardState {
                resolved_base_path: wizard.resolved_base_path.clone(),
                identity: Some(WizardIdentity {
                    profile_name: "SoldierOne".to_owned(),
                    player_name: "^3Soldier^7One".to_owned(),
                    sensitivity: 3.0,
                    invert_mouse: false,
                }),
                ..Default::default()
            };
            w.eula_checked = true;
            complete_onboarding(
                &w,
                &mut cvars.0,
                &home_owned,
                DEFAULT_GAME,
                &mut confirmed,
                &mut next,
            );
        },
    );
    app.update();
    app.update();

    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::MainMenu
    );
    assert!(
        app.world().resource::<ClientGameSession>().vfs.is_some(),
        "VFS should mount live immediately upon completing onboarding"
    );
    assert_eq!(
        app.world().resource::<CvarStore>().0.get_str("cl_profile"),
        Some("SoldierOne")
    );
}

// -------------------------------------------------------------------------------------------------
// Scenario 7: Demo playback map state and exit cleanup (#255) and cross-plugin flows (#259)
// -------------------------------------------------------------------------------------------------

/// Builds a headless app with profile `Tester` and a mounted fake base, configs loaded.
fn loaded_headless_app(home: &Path, base: &Path, extra_startup: &[&str]) -> App {
    populate_fake_et_base(base);
    profile::create_profile(&home.join(DEFAULT_GAME), "Tester").expect("create profile");
    let mut startup = vec!["set cl_profile Tester"];
    startup.extend_from_slice(extra_startup);
    let (mut app, _) = build_headless_app(home, Some(base), &startup);
    app.world_mut()
        .write_message(EtDataPathConfirmedEvent(VfsConfig::new(
            base,
            home,
            DEFAULT_GAME,
        )));
    for _ in 0..16 {
        app.update();
        if app.world().resource::<ConfigState>().is_loaded() {
            break;
        }
    }
    assert!(app.world().resource::<ConfigState>().is_loaded());
    app
}

/// A minimal IBSP v47 holding only an entity lump.
fn entity_only_bsp(entities: &str) -> etgold_bsp::BspMap {
    let mut data = Vec::new();
    data.extend_from_slice(b"IBSP");
    data.extend_from_slice(&47i32.to_le_bytes());
    let offset = i32::try_from(8 + etgold_bsp::LUMP_COUNT * 8).unwrap();
    data.extend_from_slice(&offset.to_le_bytes());
    data.extend_from_slice(&i32::try_from(entities.len()).unwrap().to_le_bytes());
    for _ in 1..etgold_bsp::LUMP_COUNT {
        data.extend_from_slice(&[0u8; 8]);
    }
    data.extend_from_slice(entities.as_bytes());
    etgold_bsp::BspMap::parse(&data).expect("entity-only bsp parses")
}

/// A `.dm_84` of `oasis` with `count` 50 ms snapshots.
fn oasis_demo(count: i32) -> Vec<u8> {
    use etgold_net::{
        DemoWriter, Gamestate, MAX_MSGLEN, MsgWriter, PlayerState, ProtocolProfile, Snapshot,
        SvcOp, write_snapshot,
    };
    const PROFILE: ProtocolProfile = ProtocolProfile::EtLegacy;
    let mut configstrings = std::collections::BTreeMap::new();
    configstrings.insert(0, r"\mapname\oasis\sv_hostname\Gold".to_owned());
    configstrings.insert(1, r"\sv_serverid\77\sv_fps\20".to_owned());
    let gs = Gamestate {
        server_command_sequence: 1,
        configstrings,
        client_num: 0,
        checksum_feed: 7,
        ..Gamestate::default()
    };
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, 100, PROFILE).unwrap();
    for i in 0..count {
        let time = 50_000 + i * 50;
        let snap = Snapshot {
            server_time: time,
            message_num: 100 + i,
            delta_num: -1,
            area_mask: vec![0xff],
            player_state: PlayerState {
                command_time: time,
                ..PlayerState::default()
            },
            valid: true,
            ..Snapshot::default()
        };
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.set_bitstream();
        w.write_long(0).unwrap();
        write_snapshot(&mut w, &snap, None, &gs.baselines, PROFILE).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        writer
            .write_message(snap.message_num, &w.into_bytes())
            .unwrap();
    }
    writer.finish().unwrap()
}

#[derive(Resource, Default)]
struct RecordedLoopClears(usize);

fn record_loop_clears_system(
    mut reader: MessageReader<ClearLoopingSoundsEvent>,
    mut out: ResMut<RecordedLoopClears>,
) {
    out.0 += reader.read().count();
}

#[test]
fn scenario_7_demo_playback_loads_map_state_and_cleans_up_on_stop() {
    let home = TempDir::new("scenario7_home");
    let base = TempDir::new("scenario7_base");
    let mut app = loaded_headless_app(home.path(), base.path(), &[]);
    app.init_resource::<RecordedMusicCommands>()
        .init_resource::<RecordedLoopClears>()
        .init_resource::<RecordedMapLoads>()
        .add_systems(
            Update,
            (
                record_music_commands_system,
                record_loop_clears_system,
                record_map_loads_system,
            ),
        );
    let demos = home.path().join(DEFAULT_GAME).join("demos");
    std::fs::create_dir_all(&demos).unwrap();
    std::fs::write(demos.join("parity.dm_84"), oasis_demo(60)).unwrap();

    // `oasis` is already resident from an earlier load (another VFS mount): stale for the demo.
    let bsp = Arc::new(entity_only_bsp(
        r#"{
"classname" "worldspawn"
"mapcoordsmins" "-1024 1024"
"mapcoordsmaxs" "1024 -1024"
}
{
"classname" "target_location"
"message" "Gold Bank"
"origin" "100 200 0"
}
{
"classname" "info_train_spline_main"
"targetname" "s1"
"target" "s2"
"origin" "0 0 0"
}
{
"classname" "info_train_spline_main"
"targetname" "s2"
"origin" "512 0 0"
}
"#,
    ));
    {
        let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
        loaded.map_name = Some("oasis".to_owned());
        loaded.bsp = Some(Arc::clone(&bsp));
    }
    app.update();

    app.world_mut()
        .write_message(ConsoleCommandEvent("demo parity".to_owned()));
    app.update();
    app.update();
    assert_eq!(
        app.world().resource::<DemoPlayback>().phase,
        DemoPhase::Loading {
            map: "oasis".to_owned()
        },
        "a same-name map loaded before the demo's request must not finish loading"
    );
    assert!(
        app.world()
            .resource::<RecordedMapLoads>()
            .0
            .iter()
            .any(|m| m == "oasis")
    );
    // `load_map_audio_scripts` loaded the `oasis.sps` speakers for the request.
    assert!(!app.world().resource::<ScriptSpeakers>().speakers.is_empty());

    // The renderer commits the requested map.
    app.world_mut()
        .resource_mut::<LoadedMapAssets>()
        .set_changed();
    app.update();
    app.update();
    assert_eq!(
        app.world().resource::<DemoPlayback>().phase,
        DemoPhase::Playing
    );
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::InGame
    );
    {
        let session = app.world().resource::<ClientGameSession>();
        assert_eq!(
            session.cgame.prediction.splines.len(),
            2,
            "demo map load builds the spline paths (`BG_BuildSplinePaths`)"
        );
        let location = session
            .cgame
            .state
            .map_locations
            .closest(glam::Vec3::new(90.0, 190.0, 0.0))
            .map(|l| l.name.clone());
        assert_eq!(location.as_deref(), Some("Gold Bank"));
    }

    // `toggle cl_freezeDemo` (a classic bind) holds the demo clock; toggling again resumes.
    let clock = |app: &App| app.world().resource::<DemoPlayback>().clock.server_time();
    step_with_dt(&mut app, Duration::from_millis(100));
    app.world_mut()
        .write_message(ConsoleCommandEvent("toggle cl_freezeDemo".to_owned()));
    step_with_dt(&mut app, Duration::from_millis(100));
    let frozen_at = clock(&app);
    for _ in 0..3 {
        step_with_dt(&mut app, Duration::from_millis(100));
    }
    assert_eq!(clock(&app), frozen_at, "cl_freezeDemo 1 pauses playback");
    assert!(app.world().resource::<DemoPlayback>().paused);
    app.world_mut()
        .write_message(ConsoleCommandEvent("toggle cl_freezeDemo".to_owned()));
    for _ in 0..3 {
        step_with_dt(&mut app, Duration::from_millis(100));
    }
    assert!(clock(&app) > frozen_at, "cl_freezeDemo 0 resumes playback");

    // Leave playback frozen and decorated with a decal, then stop it.
    app.world_mut()
        .write_message(ConsoleCommandEvent("set cl_freezeDemo 1".to_owned()));
    app.update();
    app.world_mut().resource_mut::<DecalPool>().push(
        Vec3::ZERO,
        Vec3::Y,
        8.0,
        DecalKind::BulletHole,
        None,
    );
    app.world_mut()
        .resource_mut::<RecordedMusicCommands>()
        .0
        .clear();
    app.world_mut().resource_mut::<RecordedLoopClears>().0 = 0;
    app.world_mut()
        .write_message(ConsoleCommandEvent("stopdemo".to_owned()));
    app.update();
    app.update();
    let world = app.world();
    assert!(!world.resource::<DemoPlayback>().active());
    assert_eq!(
        *world.resource::<State<UiScreen>>().get(),
        UiScreen::MainMenu
    );
    assert!(
        world.resource::<ScriptSpeakers>().speakers.is_empty(),
        "demo script speakers must not leak into the menu"
    );
    assert!(
        world.resource::<DecalPool>().is_empty(),
        "demo decals cleared"
    );
    assert!(
        world.resource::<RecordedLoopClears>().0 > 0,
        "looping sounds stopped"
    );
    assert!(
        world
            .resource::<RecordedMusicCommands>()
            .0
            .iter()
            .any(|c| matches!(c, MusicCommand::Stop { .. })),
        "demo music stopped"
    );
    assert_eq!(
        world.resource::<CvarStore>().0.get_str("cl_freezeDemo"),
        Some("0"),
        "CL_Disconnect unfreezes demo playback"
    );
}

#[derive(Resource, Default)]
struct RecordedScreenshots(Vec<ScreenshotRequest>);

fn record_screenshots_system(
    mut reader: MessageReader<ScreenshotRequest>,
    mut out: ResMut<RecordedScreenshots>,
) {
    out.0.extend(reader.read().cloned());
}

#[test]
fn scenario_8_full_plugin_graph_startup_and_cross_plugin_commands() {
    let home = TempDir::new("scenario8_home");
    let base = TempDir::new("scenario8_base");
    // `+set logfile 2 +demo missing_demo`: the startup command runs once the configs loaded.
    let mut app = loaded_headless_app(
        home.path(),
        base.path(),
        &["set logfile 2", "demo missing_demo"],
    );
    app.init_resource::<RecordedScreenshots>()
        .add_systems(Update, record_screenshots_system);
    for _ in 0..4 {
        app.update();
    }

    // Registration races between plugins' `Startup` systems resolve to one default.
    let cvars = &app.world().resource::<CvarStore>().0;
    assert_eq!(cvars.get_str("cg_autoAction"), Some("4"));
    assert_eq!(cvars.get_str("cl_freezeDemo"), Some("0"));
    assert!(cvars.get("r_displayRefresh").is_some());

    // `+demo` reached the demo plugin through the startup command buffer.
    let console = app.world().resource::<ConsoleState>().plain_text();
    assert!(
        console.contains("Can't find demos/missing_demo.dm_84"),
        "console: {console}"
    );
    assert!(!app.world().resource::<DemoPlayback>().active());

    // `autoscreenshot` and `vid_restart` route through the command registry to their plugins.
    app.world_mut()
        .write_message(ConsoleCommandEvent("autoscreenshot".to_owned()));
    app.world_mut()
        .write_message(ConsoleCommandEvent("vid_restart".to_owned()));
    app.update();
    app.update();
    assert!(
        app.world()
            .resource::<RecordedScreenshots>()
            .0
            .iter()
            .any(|r| r.name.is_some() && !r.levelshot),
        "autoscreenshot requests a named capture"
    );
    assert!(
        app.world()
            .resource::<etgold_client::ui::video::VideoState>()
            .restart_requested,
        "vid_restart reached VideoSettingsPlugin"
    );

    // `logfile 2` wrote the console (including the `+demo` error) to the homepath.
    let log = home.path().join(DEFAULT_GAME).join("etconsole.log");
    let mut text = String::new();
    for _ in 0..50 {
        app.update();
        text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("missing_demo") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(text.contains("missing_demo"), "etconsole.log: {text}");
}
