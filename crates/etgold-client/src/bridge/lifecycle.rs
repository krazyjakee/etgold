//! Connection lifecycle glue (#52): drives [`ConnectionUiState`] and the [`UiScreen`] from the
//! live connection, handles the connection dialogs' actions, and parses `et://` launch
//! arguments (`Sys_BuildCommandLine` + `CL_Connect_f` in ET:Legacy).

use bevy::prelude::*;
use etgold_net::{ConnectionState, ServerTarget};
use etgold_vfs::Vfs;

use super::net_loop::{self, LinkPhase};
use super::{ClientGameSession, quote_arg};
use crate::input::ConsoleCommandEvent;
use crate::ui::connection::{
    ConnectStage, ConnectionUiAction, ConnectionUiState, LevelshotImage, connect_target,
};
use crate::ui::{ServerBrowserState, UiScreen};

/// Console commands for `et://` launch arguments (`etl et://host:27960/pass`).
///
/// As in `Sys_BuildCommandLine`, an `et://` argument not already preceded by `+connect` becomes
/// `connect "<url>"`; a trailing `?session` query is dropped. Invalid URLs are ignored. `main.rs`
/// feeds the result to the command buffer at startup.
#[must_use]
pub fn launch_connect_commands<S: AsRef<str>>(args: &[S]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        let arg = arg.as_ref().trim();
        if !arg
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("et://"))
        {
            continue;
        }
        let after_connect = i > 0 && args[i - 1].as_ref().trim().eq_ignore_ascii_case("+connect");
        if after_connect {
            continue;
        }
        let url = arg.split_once('?').map_or(arg, |(u, _)| u);
        let url = url.trim_end_matches('/');
        if ServerTarget::parse(url).is_ok() {
            out.push(format!("connect {}", quote_arg(url)));
        }
    }
    out
}

/// `cls.servername` for a `connect` target (strips `et://` and the password).
#[must_use]
pub fn display_server(target: &str) -> String {
    ServerTarget::parse(target).map_or_else(|_| target.to_owned(), |t| t.server_name)
}

/// The connecting-screen stage for the net state and link phase (`None` when not connecting).
#[must_use]
pub fn connect_stage(
    state: ConnectionState,
    awaiting_info: bool,
    phase: &LinkPhase,
    downloading: bool,
) -> Option<ConnectStage> {
    if downloading {
        return Some(ConnectStage::Downloading);
    }
    match phase {
        LinkPhase::Idle | LinkPhase::Active => None,
        LinkPhase::Downloading => Some(ConnectStage::Downloading),
        LinkPhase::Loading { .. } => Some(ConnectStage::Loading),
        LinkPhase::Handshake => Some(match state {
            ConnectionState::Disconnected | ConnectionState::Challenging => {
                ConnectStage::Challenging
            }
            ConnectionState::Connecting if awaiting_info => ConnectStage::ServerInfo,
            ConnectionState::Connecting => ConnectStage::Connecting,
            _ => ConnectStage::Gamestate,
        }),
    }
}

/// Screen to switch to, if any, for the current stage / phase.
#[must_use]
pub fn desired_screen(
    current: UiScreen,
    stage: Option<ConnectStage>,
    phase: &LinkPhase,
) -> Option<UiScreen> {
    let connecting_screen = matches!(current, UiScreen::Connecting | UiScreen::Downloading);
    let want = match stage {
        Some(ConnectStage::Downloading) => UiScreen::Downloading,
        Some(_) => UiScreen::Connecting,
        None if !connecting_screen => return None,
        None if *phase == LinkPhase::Active => UiScreen::InGame,
        None => UiScreen::ServerBrowser,
    };
    (want != current).then_some(want)
}

/// `COM_Parse`-style tokens of an `.arena` file: quoted strings, `{`, `}`, bare words.
fn arena_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '/' {
            chars.next();
            if chars.peek() == Some(&'/') {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                out.push("/".to_owned());
            }
        } else if c == '"' {
            chars.next();
            out.push(chars.by_ref().take_while(|&c| c != '"').collect());
        } else if c == '{' || c == '}' {
            chars.next();
            out.push(c.to_string());
        } else {
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || matches!(c, '"' | '{' | '}') {
                    break;
                }
                word.push(c);
                chars.next();
            }
            out.push(word);
        }
    }
    out
}

/// `.arena` `longname` and `briefing` for `map`. Both the stock `*` line break and the literal
/// `\n` escape community mappers use (e.g. `xmas-town`) become real newlines.
#[must_use]
pub fn parse_arena(text: &str, map: &str) -> Option<(String, String)> {
    let tokens = arena_tokens(text);
    let mut iter = tokens.iter();
    while let Some(tok) = iter.next() {
        if tok != "{" {
            continue;
        }
        let mut block: Vec<(String, String)> = Vec::new();
        while let Some(key) = iter.next() {
            if key == "}" {
                break;
            }
            if let Some(value) = iter.next() {
                block.push((key.to_ascii_lowercase(), value.clone()));
            }
        }
        let is_map = block
            .iter()
            .any(|(k, v)| k == "map" && v.eq_ignore_ascii_case(map));
        if is_map {
            let get = |key: &str| {
                block
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.replace("\\n", "\n").replace('*', "\n"))
                    .unwrap_or_default()
            };
            let briefing = get("briefing");
            let description = if briefing.is_empty() {
                get("description")
            } else {
                briefing
            };
            return Some((get("longname"), description));
        }
    }
    None
}

fn load_arena(vfs: &Vfs, map: &str) -> Option<(String, String)> {
    // Stock arena files use Windows-1252 bytes (e.g. 0xFC `ü` in radar.arena, 0x92 `’` in
    // oasis.arena), so decode UTF-8 with Windows-1252 fallback rather than failing or inserting
    // U+FFFD replacement characters. Look past active-map scoping so intermission map-vote entries
    // from custom `.bsp` or `.egw` archives (such as `ironvalley.pk3`) still resolve their title
    // and briefing while another map is loaded.
    let direct = format!("scripts/{map}.arena");
    if let Ok(text) = vfs
        .read_text(&direct)
        .or_else(|_| vfs.read_discoverable_text(&direct))
        && let Some(found) = parse_arena(&text, map)
    {
        return Some(found);
    }
    vfs.list_discoverable_files("scripts", Some("arena"))
        .ok()?
        .iter()
        .filter_map(|path| {
            vfs.read_text(path)
                .or_else(|_| vfs.read_discoverable_text(path))
                .ok()
        })
        .find_map(|text| parse_arena(&text, map))
}

/// Largest levelshot edge accepted from a (possibly autodownloaded, untrusted) `.pk3`.
const LEVELSHOT_MAX_DIMENSION: u32 = 4096;
/// Decoder allocation budget for one levelshot (covers a 4096x4096 RGBA8 image).
const LEVELSHOT_MAX_ALLOC: u64 = 64 * 1024 * 1024;

/// Decodes a levelshot with dimension and allocation limits, so a tiny crafted image header
/// cannot make the decoder allocate gigabytes.
fn decode_levelshot(bytes: &[u8], format: image::ImageFormat) -> Option<image::DynamicImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(LEVELSHOT_MAX_DIMENSION);
    limits.max_image_height = Some(LEVELSHOT_MAX_DIMENSION);
    limits.max_alloc = Some(LEVELSHOT_MAX_ALLOC);
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits);
    reader
        .decode()
        .ok()
        .filter(|img| img.width() > 0 && img.height() > 0)
}

fn load_levelshot(vfs: &Vfs, map: &str) -> Option<LevelshotImage> {
    for (ext, format) in [
        ("jpg", image::ImageFormat::Jpeg),
        ("tga", image::ImageFormat::Tga),
        ("png", image::ImageFormat::Png),
    ] {
        let Ok(bytes) = vfs.read_bytes(&format!("levelshots/{map}.{ext}")) else {
            continue;
        };
        if let Some(img) = decode_levelshot(&bytes, format) {
            let rgba = img.to_rgba8();
            return Some(LevelshotImage {
                map: map.to_owned(),
                size: [rgba.width() as usize, rgba.height() as usize],
                rgba: rgba.into_raw(),
            });
        }
    }
    None
}

/// Maximum seconds to hold `UiScreen::Connecting` while GPU shader pipelines warm up (#320),
/// preventing an indefinite stall if a dynamic material keeps queueing pipelines.
const MAX_PIPELINE_WARMUP_HOLD_SECS: f64 = 6.0;

/// `Update`: refreshes the connecting-screen view-model and switches screens as the link moves
/// between handshake, download, loading, GPU shader warmup, and in-game.
#[allow(clippy::too_many_arguments)]
pub fn sync_connection_ui_system(
    time: Res<Time<Real>>,
    session: Res<ClientGameSession>,
    browser: Res<ServerBrowserState>,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut ui: ResMut<ConnectionUiState>,
    pipelines_ready: Option<Res<crate::render::pipeline_warmup::RenderPipelinesReady>>,
    warmup: Option<Res<crate::render::pipeline_warmup::PipelineWarmupState>>,
    loaded_map: Option<Res<crate::render::LoadedMapAssets>>,
    map_load: Option<Res<crate::render::MapLoadState>>,
    mut warmup_hold_since: Local<Option<f64>>,
) {
    let (state, awaiting_info) = session
        .net
        .as_ref()
        .map_or((ConnectionState::Disconnected, false), |n| {
            (n.state(), n.awaiting_server_info())
        });
    let mut stage = connect_stage(
        state,
        awaiting_info,
        &session.link.phase,
        session.download.is_active(),
    );

    // Hold the simplified loading screen while the server link is already `LinkPhase::Active`
    // (keeping network keepalives/usercmds flowing) until CPU map chunks and GPU shader
    // pipelines finish warming up (#320). Headless tests have `frames_rendered() == 0`.
    let current_screen = *screen.get();
    if stage.is_none()
        && current_screen == UiScreen::Connecting
        && session.link.phase == LinkPhase::Active
    {
        let bsp_ptr = loaded_map
            .as_deref()
            .and_then(|m| m.bsp.as_ref())
            .map(|b| std::sync::Arc::as_ptr(b) as usize);
        let cpu_loading = map_load.as_deref().is_some_and(|m| m.is_loading());
        let gpu_warming = pipelines_ready.as_deref().is_some_and(|ready| {
            ready.frames_rendered() > 0
                && (!ready.is_ready()
                    || warmup
                        .as_deref()
                        .is_some_and(|w| w.is_map_warmup_pending(bsp_ptr)))
        });
        if cpu_loading || gpu_warming {
            let now = time.elapsed_secs_f64();
            let started = *warmup_hold_since.get_or_insert(now);
            if now - started < MAX_PIPELINE_WARMUP_HOLD_SECS {
                stage = Some(ConnectStage::WarmingPipelines);
            }
        } else {
            *warmup_hold_since = None;
        }
    } else {
        *warmup_hold_since = None;
    }

    if ui.stage != stage {
        ui.stage = stage;
    }
    if let Some(next) = desired_screen(current_screen, stage, &session.link.phase) {
        next_screen.set(next);
    }
    if stage.is_none() {
        return;
    }

    if let Some(target) = &session.target_server {
        let server = display_server(target);
        if ui.server != server {
            ui.server = server;
        }
    }
    ui.elapsed_secs = (time.elapsed_secs_f64() - session.link.phase_started_secs).max(0.0);

    let hostname = if session.cgame.state.match_info.hostname.is_empty() {
        session
            .net
            .as_ref()
            .and_then(|n| n.server_addr())
            .and_then(|addr| browser.servers.iter().find(|s| s.address == addr))
            .map(|s| s.hostname.clone())
            .unwrap_or_default()
    } else {
        session.cgame.state.match_info.hostname.clone()
    };
    if ui.hostname != hostname {
        ui.hostname = hostname;
    }

    let gamestate = session.net.as_ref().and_then(|n| n.gamestate());
    let (motd, pure) = connection_motd_and_pure(
        gamestate.map(|gs| &gs.configstrings),
        session
            .net
            .as_ref()
            .and_then(|n| n.server_addr())
            .and_then(|addr| browser.servers.iter().find(|s| s.address == addr))
            .map(|s| s.pure),
    );
    if ui.motd != motd {
        ui.motd = motd;
    }
    if ui.pure != pure {
        ui.pure = pure;
    }

    let map = match &session.link.phase {
        LinkPhase::Loading { map } => map.clone(),
        LinkPhase::Active if stage == Some(ConnectStage::WarmingPipelines) => ui.map.clone(),
        _ => String::new(),
    };
    if ui.map != map {
        ui.map = map.clone();
        ui.map_title = session.cgame.state.match_info.map_message.clone();
        ui.briefing.clear();
        ui.levelshot = None;
        if let (false, Some(vfs)) = (map.is_empty(), session.vfs.as_deref()) {
            if let Some((title, briefing)) = load_arena(vfs, &map) {
                if !title.is_empty() {
                    ui.map_title = title;
                }
                ui.briefing = briefing;
            }
            ui.levelshot = load_levelshot(vfs, &map);
        }
    }
}

/// `CS_MOTD` text and `sv_pure` for the connecting screen: the gamestate's configstrings when
/// one arrived (`CS_SYSTEMINFO` `sv_pure`), else the browser row's `getinfo` `pure` flag.
#[must_use]
pub fn connection_motd_and_pure(
    configstrings: Option<&std::collections::BTreeMap<u16, String>>,
    browser_pure: Option<bool>,
) -> (String, Option<bool>) {
    let Some(cs) = configstrings else {
        return (String::new(), browser_pure);
    };
    let motd = cs.get(&etgold_cgame::CS_MOTD).cloned().unwrap_or_default();
    let pure = cs
        .get(&etgold_cgame::CS_SYSTEMINFO)
        .and_then(|info| {
            etgold_cvar::InfoString::parse(info)
                .get("sv_pure")
                .and_then(|v| v.trim().parse::<i32>().ok())
        })
        .map(|v| v != 0)
        .or(browser_pure);
    (motd, pure)
}

/// Whether the server's audio (`CS_MUSIC`, map speakers) may be playing: a gamestate arrived.
fn has_session_audio(phase: &LinkPhase) -> bool {
    !matches!(phase, LinkPhase::Idle | LinkPhase::Handshake)
}

/// `Update`: Abort / Connect from the connecting screen and dialogs.
pub fn handle_connection_ui_actions_system(
    mut reader: MessageReader<ConnectionUiAction>,
    mut session: ResMut<ClientGameSession>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
    mut cmds: Commands,
    mut audio: net_loop::NetAudioParams<'_>,
) {
    for action in reader.read() {
        match action {
            ConnectionUiAction::Abort => {
                // `CL_Disconnect`: the gamestate may already have started the server's music
                // and map speakers while loading; stop them with the connection.
                let stop_music = has_session_audio(&session.link.phase);
                net_loop::disconnect(&mut session);
                if let Some(speakers) = audio.speakers.as_deref_mut() {
                    speakers.clear(&mut cmds);
                }
                audio
                    .clear_sounds
                    .write(crate::audio::ClearLoopingSoundsEvent);
                if stop_music {
                    audio
                        .music
                        .write(crate::audio::MusicCommand::Stop { fade_out_ms: 0 });
                }
                next_screen.set(UiScreen::ServerBrowser);
            }
            ConnectionUiAction::Connect { server, password } => {
                let target = connect_target(server, password.as_deref());
                commands.write(ConsoleCommandEvent(format!(
                    "connect {}",
                    quote_arg(&target)
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(width, height)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn levelshot_decoding_rejects_oversized_dimensions() {
        let ok = decode_levelshot(&png(16, 8), image::ImageFormat::Png).unwrap();
        assert_eq!((ok.width(), ok.height()), (16, 8));
        let wide = png(LEVELSHOT_MAX_DIMENSION + 1, 1);
        assert!(decode_levelshot(&wide, image::ImageFormat::Png).is_none());
        let tall = png(1, LEVELSHOT_MAX_DIMENSION + 1);
        assert!(decode_levelshot(&tall, image::ImageFormat::Png).is_none());
    }

    #[test]
    fn et_urls_on_the_command_line_become_connect_commands() {
        assert_eq!(
            launch_connect_commands(&["etgold", "et://1.2.3.4:27961/secret?session=1"]),
            vec!["connect \"et://1.2.3.4:27961/secret\"".to_owned()]
        );
        assert_eq!(
            launch_connect_commands(&["ET://[::1]/"]),
            vec!["connect \"ET://[::1]\"".to_owned()]
        );
        // Already preceded by `+connect`, or not an et:// URL.
        assert!(launch_connect_commands(&["+connect", "et://1.2.3.4", "+set", "x"]).is_empty());
        assert!(launch_connect_commands(&["et://"]).is_empty());
    }

    #[test]
    fn display_server_hides_the_password() {
        assert_eq!(display_server("et://1.2.3.4:27960/pw"), "1.2.3.4:27960");
        assert_eq!(display_server("host"), "host");
    }

    #[test]
    fn stages_follow_the_handshake_and_link_phase() {
        use ConnectionState as S;
        let hs = LinkPhase::Handshake;
        assert_eq!(
            connect_stage(S::Challenging, false, &hs, false),
            Some(ConnectStage::Challenging)
        );
        assert_eq!(
            connect_stage(S::Connecting, true, &hs, false),
            Some(ConnectStage::ServerInfo)
        );
        assert_eq!(
            connect_stage(S::Connecting, false, &hs, false),
            Some(ConnectStage::Connecting)
        );
        assert_eq!(
            connect_stage(S::Connected, false, &hs, false),
            Some(ConnectStage::Gamestate)
        );
        let loading = LinkPhase::Loading {
            map: "oasis".to_owned(),
        };
        assert_eq!(
            connect_stage(S::Primed, false, &loading, false),
            Some(ConnectStage::Loading)
        );
        assert_eq!(
            connect_stage(S::Disconnected, false, &LinkPhase::Idle, true),
            Some(ConnectStage::Downloading)
        );
        assert_eq!(
            connect_stage(S::Active, false, &LinkPhase::Active, false),
            None
        );
    }

    #[test]
    fn screens_follow_the_connection() {
        let hs = LinkPhase::Handshake;
        assert_eq!(
            desired_screen(
                UiScreen::ServerBrowser,
                Some(ConnectStage::Challenging),
                &hs
            ),
            Some(UiScreen::Connecting)
        );
        assert_eq!(
            desired_screen(UiScreen::Connecting, Some(ConnectStage::Downloading), &hs),
            Some(UiScreen::Downloading)
        );
        assert_eq!(
            desired_screen(UiScreen::Connecting, None, &LinkPhase::Active),
            Some(UiScreen::InGame)
        );
        assert_eq!(
            desired_screen(UiScreen::Downloading, None, &LinkPhase::Idle),
            Some(UiScreen::ServerBrowser)
        );
        // Local map exploration (`map oasis`) is left alone.
        assert_eq!(
            desired_screen(UiScreen::InGame, None, &LinkPhase::Idle),
            None
        );
        assert_eq!(
            desired_screen(UiScreen::Connecting, Some(ConnectStage::Loading), &hs),
            None
        );
    }

    #[test]
    fn abort_while_loading_stops_the_server_audio() {
        use crate::audio::{ClearLoopingSoundsEvent, MusicCommand, ScriptSpeakers};

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<ClientGameSession>()
            .init_resource::<ScriptSpeakers>()
            .add_message::<ConnectionUiAction>()
            .add_message::<ConsoleCommandEvent>()
            .add_message::<MusicCommand>()
            .add_message::<ClearLoopingSoundsEvent>()
            .add_systems(Update, handle_connection_ui_actions_system);

        let abort = |app: &mut App, phase: LinkPhase| {
            {
                let mut session = app.world_mut().resource_mut::<ClientGameSession>();
                session.link.phase = phase;
            }
            app.world_mut().write_message(ConnectionUiAction::Abort);
            app.update();
            let music: Vec<MusicCommand> = app
                .world()
                .resource::<Messages<MusicCommand>>()
                .iter_current_update_messages()
                .cloned()
                .collect();
            let cleared = app
                .world()
                .resource::<Messages<ClearLoopingSoundsEvent>>()
                .iter_current_update_messages()
                .count();
            let session = app.world().resource::<ClientGameSession>();
            assert_eq!(session.link.phase, LinkPhase::Idle);
            assert!(session.target_server.is_none());
            (music, cleared)
        };

        // The gamestate started `CS_MUSIC` and the map's speakers.
        let loading = LinkPhase::Loading {
            map: "oasis".to_owned(),
        };
        let (music, cleared) = abort(&mut app, loading);
        assert_eq!(music, vec![MusicCommand::Stop { fade_out_ms: 0 }]);
        assert_eq!(cleared, 1);

        // Still challenging: no server music yet, so the menu music is left alone.
        let (music, cleared) = abort(&mut app, LinkPhase::Handshake);
        assert!(music.is_empty());
        assert_eq!(cleared, 1);
    }

    #[test]
    fn arena_files_provide_title_and_briefing() {
        let text = r#"{
            map "battery"
            longname "Battery"
            briefing "Allied forces must*destroy the guns."
        }
        {
            map "oasis"
            longname "Siwa Oasis"
            briefing "Axis*defend."
        }"#;
        assert_eq!(
            parse_arena(text, "oasis"),
            Some(("Siwa Oasis".to_owned(), "Axis\ndefend.".to_owned()))
        );
        assert_eq!(parse_arena(text, "fueldump"), None);
    }

    /// Community `.arena` files write line breaks as a literal `\n` escape.
    #[test]
    fn arena_literal_backslash_n_is_a_line_break() {
        let text = r#"{
            map "xmas-town"
            longname "Xmas Town"
            briefing "Xmas Town\n\nHave fun\nwww.example.com"
        }"#;
        assert_eq!(
            parse_arena(text, "xmas-town"),
            Some((
                "Xmas Town".to_owned(),
                "Xmas Town\n\nHave fun\nwww.example.com".to_owned()
            ))
        );
    }

    /// Stock `oasis.arena` (0x92 `’`) and `radar.arena` (0xFC `ü`) use Windows-1252 bytes; both
    /// must decode to their proper Unicode characters rather than failing or emitting U+FFFD.
    #[test]
    fn arena_with_non_utf8_bytes_still_loads() {
        let tmp = std::env::temp_dir().join(format!("etgold_arena_{}", std::process::id()));
        let scripts = tmp.join("base/etmain/scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let mut oasis = b"{\n map \"oasis\"\n longname \"Siwa Oasis\"\n briefing \"Axis".to_vec();
        oasis.push(0x92);
        oasis.extend_from_slice(b"s defend.\"\n}\n");
        std::fs::write(scripts.join("oasis.arena"), &oasis).unwrap();
        let mut radar = b"{\n map \"radar\"\n longname \"W".to_vec();
        radar.extend_from_slice(
            b"\xfcrzburg Radar\"\n briefing \"Axis W\xfcrzburg 62A radar.\"\n}\n",
        );
        std::fs::write(scripts.join("radar.arena"), &radar).unwrap();
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(
            tmp.join("base"),
            tmp.join("home"),
            "etmain",
        ))
        .unwrap();
        let (title, briefing) = load_arena(&vfs, "oasis").expect("oasis arena loads");
        assert_eq!(title, "Siwa Oasis");
        assert_eq!(briefing, "Axis\u{2019}s defend.");
        let (radar_title, radar_briefing) = load_arena(&vfs, "radar").expect("radar arena loads");
        assert_eq!(radar_title, "Würzburg Radar");
        assert_eq!(radar_briefing, "Axis Würzburg 62A radar.");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn connecting_screen_reads_cs_motd_and_systeminfo_pure() {
        // No gamestate yet: only the browser row's `getinfo` pure flag is known.
        assert_eq!(
            connection_motd_and_pure(None, Some(true)),
            (String::new(), Some(true))
        );
        assert_eq!(connection_motd_and_pure(None, None), (String::new(), None));

        let mut cs = std::collections::BTreeMap::new();
        cs.insert(
            etgold_cgame::CS_SYSTEMINFO,
            r"\sv_serverid\7\sv_pure\0".to_owned(),
        );
        cs.insert(etgold_cgame::CS_MOTD, "^3Welcome to ^1Gold".to_owned());
        assert_eq!(
            connection_motd_and_pure(Some(&cs), Some(true)),
            ("^3Welcome to ^1Gold".to_owned(), Some(false)),
            "the gamestate's sv_pure wins over the browser row"
        );
        cs.insert(etgold_cgame::CS_SYSTEMINFO, r"\sv_pure\1".to_owned());
        cs.remove(&etgold_cgame::CS_MOTD);
        assert_eq!(
            connection_motd_and_pure(Some(&cs), None),
            (String::new(), Some(true))
        );
        cs.insert(etgold_cgame::CS_SYSTEMINFO, r"\sv_fps\20".to_owned());
        assert_eq!(
            connection_motd_and_pure(Some(&cs), Some(false)).1,
            Some(false)
        );
    }
}
