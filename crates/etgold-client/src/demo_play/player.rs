//! Demo player (`CL_PlayDemo_f`, `CL_DemoRun`, `CL_DemoCompleted`, `pausedemo`, `seek`,
//! `rewind`, `fastforward`, `timescale`, `timedemo`, `freecam` from ET:Legacy
//! `src/client/cl_demo.c` and `cgame/cg_consolecmds.c`).
//!
//! [`DemoPlayback`] replaces the live [`etgold_net::NetClient`]: the live connection is closed,
//! [`DemoReader`] events go into the same [`etgold_cgame::CGameRuntime`] as live packets, no
//! usercmds are created, and the cgame frame is filled into the bridge's [`LiveFrame`] so
//! camera, world, HUD, audio and VFX run unchanged. The cgame runs with `cg_nopredict 1`, so the
//! view is the interpolated recorded playerstate instead of a prediction.

use std::sync::Arc;
use std::time::Instant;

use bevy::ecs::change_detection::Tick;
use bevy::ecs::system::SystemChangeTick;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::{CGameFrameInput, CGameModule, CGameOutput, CGameRenderEvent};
use etgold_cvar::CvarRegistry;
use etgold_net::{ClientEvent, DemoInfo, DemoReader, Gamestate, NetError};
use etgold_physics::ClipMap;
use tracing::{debug, info, warn};

use crate::audio::{
    AudioVfs, ClearLoopingSoundsEvent, MENU_MUSIC_TRACK, MusicCommand, ScriptSpeakers,
    is_menu_music_screen, music_from_configstrings, parse_music_server_command,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::{
    CvarEngine, LinkPhase, LiveFrame, load_cgame_map_entities, loaded_map_is_current,
    normalize_map_name,
};
use crate::render::{FreeCamController, LoadMapRequest, LoadedMapAssets, MapVfsResource};
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// `timescale` lower clamp (`0` freezes the demo clock).
pub const MIN_TIMESCALE: f32 = 0.0;
/// `timescale` upper clamp.
pub const MAX_TIMESCALE: f32 = 100.0;
/// Seconds allowed for the renderer to load the demo's map.
pub const DEMO_MAP_LOAD_TIMEOUT_SECS: f64 = 60.0;

/// `to - from` in ms, clamped to `0..=i32::MAX` (demo times are untrusted).
fn span_ms(from: i32, to: i32) -> i32 {
    i32::try_from((i64::from(to) - i64::from(from)).max(0)).unwrap_or(i32::MAX)
}

/// Clamps a `timescale` value; non-finite values mean `1`.
#[must_use]
pub fn clamp_timescale(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_TIMESCALE, MAX_TIMESCALE)
    } else {
        1.0
    }
}

/// Demo playback clock (`cl.serverTime` + `di.Overf` sub-millisecond carry).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DemoClock {
    server_time: i32,
    frac: f64,
}

impl DemoClock {
    /// Current playback server time.
    #[must_use]
    pub fn server_time(&self) -> i32 {
        self.server_time
    }

    /// Sub-millisecond fractional carry in `[0.0, 1.0)` for smooth high-FPS interpolation.
    #[must_use]
    pub fn sub_ms(&self) -> f32 {
        (self.frac as f32).clamp(0.0, 0.9999)
    }

    /// Jumps to `server_time` (seek).
    pub fn set(&mut self, server_time: i32) {
        self.server_time = server_time;
        self.frac = 0.0;
    }

    /// Advances by `real_ms * timescale`, carrying the fraction; returns whole ms advanced.
    pub fn advance(&mut self, real_ms: f64, timescale: f32) -> i32 {
        let total = self.frac + real_ms.max(0.0) * f64::from(clamp_timescale(timescale));
        let whole = total.floor().min(f64::from(i32::MAX / 2));
        self.frac = total - whole;
        let step = whole as i32;
        self.server_time = self.server_time.saturating_add(step);
        step
    }

    /// Advances by exactly `ms` (fixed video steps).
    pub fn step(&mut self, ms: i32) {
        self.server_time = self.server_time.saturating_add(ms.max(0));
    }
}

/// Playback phase.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DemoPhase {
    /// No demo.
    #[default]
    Idle,
    /// Waiting for the renderer to load `map`.
    Loading {
        /// Bare map name.
        map: String,
    },
    /// Frames are running.
    Playing,
}

/// Maximum per-frame timing samples retained by [`TimedemoStats`] (bounds memory on long demos).
pub const MAX_TIMEDEMO_FRAME_SAMPLES: usize = 250_000;

/// Frame-time and FPS percentile summary computed from [`TimedemoStats`] (#54).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimedemoPercentiles {
    /// Minimum instantaneous FPS (`1000.0 / max_frame_ms`, worst single frame).
    pub min_fps: f64,
    /// Average FPS (`1000.0 / avg_frame_ms`).
    pub avg_fps: f64,
    /// 1% low FPS (average FPS across the slowest 1% of frames; plan §6.1 `Low` target >= 40).
    pub p1_low_fps: f64,
    /// 99th-percentile frame time in milliseconds (nearest-rank `ceil(0.99 * n) - 1`).
    pub p99_frame_ms: f64,
    /// Mean frame time in milliseconds.
    pub avg_frame_ms: f64,
    /// Worst single-frame time in milliseconds.
    pub max_frame_ms: f64,
}

/// `timedemo 1` statistics (`clc.demo.timedemo`), including per-frame timing samples for
/// `min_fps`, `avg_fps`, 1% low FPS (`p1_low_fps`), and `p99_frame_ms` reporting (#54).
#[derive(Debug, Clone)]
pub struct TimedemoStats {
    /// Frames rendered.
    pub frames: u32,
    /// Wall clock start.
    pub started: Instant,
    /// Positive finite wall-clock frame times in milliseconds (capped at
    /// [`MAX_TIMEDEMO_FRAME_SAMPLES`]).
    pub frame_times_ms: Vec<f64>,
}

impl TimedemoStats {
    /// Starts a fresh timedemo benchmark run at `started`.
    #[must_use]
    pub fn new(started: Instant) -> Self {
        Self {
            frames: 0,
            started,
            frame_times_ms: Vec::new(),
        }
    }

    /// Records one rendered frame and its wall-clock duration in milliseconds.
    pub fn record_frame(&mut self, frame_ms: f64) {
        self.frames = self.frames.saturating_add(1);
        if frame_ms.is_finite()
            && frame_ms > 0.0
            && self.frame_times_ms.len() < MAX_TIMEDEMO_FRAME_SAMPLES
        {
            self.frame_times_ms.push(frame_ms);
        }
    }

    /// Computes frame-time and FPS percentile statistics across recorded positive finite samples.
    #[must_use]
    pub fn percentiles(&self) -> Option<TimedemoPercentiles> {
        let mut sorted: Vec<f64> = self
            .frame_times_ms
            .iter()
            .copied()
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        let sum: f64 = sorted.iter().sum();
        let avg_frame_ms = sum / n as f64;
        let max_frame_ms = sorted[n - 1];
        let p99_idx = ((0.99 * n as f64).ceil() as usize)
            .saturating_sub(1)
            .min(n - 1);
        let p99_frame_ms = sorted[p99_idx];
        let p1_count = ((n as f64 * 0.01).ceil() as usize).clamp(1, n);
        let slowest_1pct_sum: f64 = sorted[n - p1_count..].iter().sum();
        let slowest_1pct_avg_ms = slowest_1pct_sum / p1_count as f64;
        Some(TimedemoPercentiles {
            min_fps: 1000.0 / max_frame_ms,
            avg_fps: 1000.0 / avg_frame_ms,
            p1_low_fps: 1000.0 / slowest_1pct_avg_ms,
            p99_frame_ms,
            avg_frame_ms,
            max_frame_ms,
        })
    }

    /// Minimum single-frame FPS (`1000.0 / max_frame_ms`).
    #[must_use]
    pub fn min_fps(&self) -> Option<f64> {
        self.percentiles().map(|p| p.min_fps)
    }

    /// Average FPS from recorded per-frame timings (`1000.0 / avg_frame_ms`).
    #[must_use]
    pub fn avg_fps(&self) -> Option<f64> {
        self.percentiles().map(|p| p.avg_fps)
    }

    /// 1% low FPS across the slowest 1% of recorded frames.
    #[must_use]
    pub fn p1_low_fps(&self) -> Option<f64> {
        self.percentiles().map(|p| p.p1_low_fps)
    }

    /// 99th-percentile frame time in milliseconds.
    #[must_use]
    pub fn p99_frame_ms(&self) -> Option<f64> {
        self.percentiles().map(|p| p.p99_frame_ms)
    }

    /// `CL_TimedemoResults` summary line (including `avg`, `1% low`, `min`, and `p99` frame time
    /// when per-frame samples are available).
    #[must_use]
    pub fn summary(&self) -> String {
        let secs = self.started.elapsed().as_secs_f64().max(1e-3);
        let wall_fps = f64::from(self.frames) / secs;
        if let Some(p) = self.percentiles() {
            let avg = p.avg_fps;
            let p1 = p.p1_low_fps;
            let min = p.min_fps;
            let p99 = p.p99_frame_ms;
            format!(
                "{} frames, {:.1} seconds: {:.1} fps \
                 (avg {avg:.1}, 1% low {p1:.1}, min {min:.1}, p99 {p99:.2} ms)",
                self.frames, secs, wall_fps,
            )
        } else {
            format!(
                "{} frames, {:.1} seconds: {:.1} fps",
                self.frames, secs, wall_fps
            )
        }
    }
}

/// What applying demo events asks of the rest of the client.
#[derive(Debug, Default)]
pub struct ApplyEffects {
    /// Music changes (`CS_MUSIC` / `mu_*` commands).
    pub music: Vec<MusicCommand>,
    /// Gamestate that triggered a map load (used to scope the VFS / `dlcache` before loading).
    pub gamestate: Option<Box<Gamestate>>,
    /// Map to load (first gamestate or a map change).
    pub load_map: Option<String>,
    /// The demo ended (`disconnect` in the stream).
    pub ended: Option<String>,
}

impl ApplyEffects {
    fn merge(&mut self, other: Self) {
        self.music.extend(other.music);
        if other.gamestate.is_some() {
            self.gamestate = other.gamestate;
        }
        if other.load_map.is_some() {
            self.load_map = other.load_map;
        }
        if other.ended.is_some() {
            self.ended = other.ended;
        }
    }
}

/// Demo playback state; `active()` while a demo is open.
#[derive(Resource, Default)]
pub struct DemoPlayback {
    /// Open demo.
    pub reader: Option<DemoReader>,
    /// Demo name as given to `demo` (`clc.demo.demoName`).
    pub name: String,
    /// Phase.
    pub phase: DemoPhase,
    /// Map currently loaded for the demo.
    pub map: String,
    /// Playback clock (`cl.serverTime`).
    pub clock: DemoClock,
    /// `cl_freezeDemo` (`pausedemo`).
    pub paused: bool,
    /// Demo `freecam` instead of the recorded view.
    pub freecam: bool,
    /// Freecam was just switched on (sync its angles from the camera).
    pub freecam_toggled: bool,
    /// World collision for the cgame view.
    pub clipmap: Option<Arc<ClipMap>>,
    /// Server command output delivered with the next cgame frame.
    pub pending_output: CGameOutput,
    /// Fixed clock step for this frame, set by video capture (`CL_VideoFrameStep`).
    pub fixed_step_ms: Option<i32>,
    /// Clock advance of the current frame in ms.
    pub frame_ms: i32,
    /// `timedemo` statistics while benchmarking.
    pub timedemo: Option<TimedemoStats>,
    /// Realtime at which loading started.
    pub loading_since: f64,
    /// Another subsystem asks to end playback (e.g. a finished `democlip`), with a message.
    pub end_request: Option<String>,
    /// Tick of the last map load request: only a map load committed after it finishes
    /// loading (a same-name map already resident may come from another VFS mount).
    pub map_requested_tick: Option<Tick>,
    /// Playback ended or was preempted: [`demo_exit_cleanup_system`] stops the demo's music,
    /// looping sounds, script speakers and decals (`CL_Disconnect` → `S_StopAllSounds`).
    pub exit_cleanup: bool,
}

/// When a demo effect was produced, for map load bookkeeping.
#[derive(Debug, Clone, Copy)]
pub struct EffectStamp {
    /// System tick that wrote the map load request.
    pub tick: Tick,
    /// Realtime seconds (load timeout start).
    pub now_secs: f64,
}

impl DemoPlayback {
    /// A demo is open (`clc.demo.playing`).
    #[must_use]
    pub fn active(&self) -> bool {
        self.reader.is_some()
    }

    /// Open demo summary.
    #[must_use]
    pub fn info(&self) -> Option<&DemoInfo> {
        self.reader.as_ref().map(DemoReader::info)
    }

    /// `(first, last)` snapshot server times of the map being played (each map change in a
    /// demo restarts the server time).
    #[must_use]
    pub fn timeline(&self) -> Option<(i32, i32)> {
        self.reader.as_ref().map(DemoReader::current_range)
    }

    /// Playback position relative to the first snapshot of the current map, in ms.
    #[must_use]
    pub fn position_ms(&self) -> i32 {
        self.timeline()
            .map_or(0, |(first, _)| span_ms(first, self.clock.server_time()))
    }

    /// Length of the current map's part of the demo, in ms.
    #[must_use]
    pub fn duration_ms(&self) -> i32 {
        self.timeline()
            .map_or(0, |(first, last)| span_ms(first, last))
    }

    /// `CL_PlayDemo_f`: closes any live connection, resets the cgame and applies the first
    /// gamestate. The map load is returned in the effects.
    pub fn start(
        &mut self,
        session: &mut ClientGameSession,
        cvars: &CvarRegistry,
        reader: DemoReader,
        name: &str,
        now_secs: f64,
    ) -> Result<ApplyEffects, String> {
        crate::bridge::net_loop::disconnect(session);
        *self = Self {
            reader: Some(reader),
            name: name.to_owned(),
            loading_since: now_secs,
            ..Self::default()
        };
        // `cg.demoPlayback`: interpolated recorded playerstate / demo camera paths.
        session.cgame.set_demo_playback(true);
        if cvars.get_i32("timedemo").unwrap_or(0) != 0 {
            self.timedemo = Some(TimedemoStats::new(Instant::now()));
        }
        let mut effects = ApplyEffects::default();
        while let Some(reader) = self.reader.as_mut() {
            let events = match reader.read_message() {
                Ok(Some(events)) => events,
                Ok(None) => break,
                Err(err) => {
                    self.stop(session);
                    return Err(format!("^1demo: {err}"));
                }
            };
            let got_gamestate = events
                .iter()
                .any(|e| matches!(e, ClientEvent::Gamestate(_)));
            effects.merge(self.apply_events(session, cvars, events, true));
            if got_gamestate {
                break;
            }
        }
        if effects.load_map.is_none() {
            self.stop(session);
            return Err("^1demo: no gamestate / mapname in demo".to_owned());
        }
        Ok(effects)
    }

    /// `CL_Disconnect` for a demo: drops the reader and the level.
    pub fn stop(&mut self, session: &mut ClientGameSession) {
        if self.active() {
            session.cgame.shutdown();
        }
        session.cgame.set_demo_playback(false);
        *self = Self::default();
    }

    /// Routes demo events into the cgame (`CL_GetServerCommand` / `CL_GetSnapshot`). With
    /// `live == false` (seeking) server command output is dropped (`S_StopAllSounds`).
    pub fn apply_events(
        &mut self,
        session: &mut ClientGameSession,
        cvars: &CvarRegistry,
        events: Vec<ClientEvent>,
        live: bool,
    ) -> ApplyEffects {
        let mut effects = ApplyEffects::default();
        for event in events {
            match event {
                ClientEvent::Gamestate(gs) => {
                    effects
                        .music
                        .extend(music_from_configstrings(&gs.configstrings));
                    let mut engine = CvarEngine {
                        cvars,
                        clipmap: ClipMap::empty(),
                        no_predict: true,
                    };
                    if let Err(err) = session.cgame.init(&mut engine) {
                        warn!(%err, "demo: cgame init failed");
                    }
                    session.cgame.prediction.config.no_predict = true;
                    if let Err(err) = session.cgame.on_gamestate(&gs) {
                        warn!(%err, "demo: cgame rejected gamestate");
                    }
                    self.pending_output = CGameOutput::default();
                    let map = normalize_map_name(&session.cgame.state.match_info.map_name);
                    if map != self.map || self.clipmap.is_none() {
                        self.map.clone_from(&map);
                        self.clipmap = None;
                        self.phase = DemoPhase::Loading { map: map.clone() };
                        effects.gamestate = Some(Box::new(gs));
                        effects.load_map = Some(map);
                    }
                }
                ClientEvent::ServerCommand { command, .. } => {
                    if live && let Some(m) = parse_music_server_command(&command) {
                        effects.music.push(m);
                    }
                    match session.cgame.on_server_command(&command) {
                        Ok(out) if live => self.pending_output.extend(out),
                        Ok(_) => {}
                        Err(err) => debug!(%err, command = %command, "demo: server command failed"),
                    }
                }
                ClientEvent::Snapshot(snap) => {
                    if snap.valid
                        && let Err(err) = session.cgame.on_snapshot(snap)
                    {
                        debug!(%err, "demo: cgame rejected snapshot");
                    }
                }
                ClientEvent::Disconnected(reason) => {
                    effects.ended = Some(reason.unwrap_or_else(|| "Demo ended".to_owned()));
                }
                _ => {}
            }
        }
        effects
    }

    /// `CL_DemoSeekMs`: moves playback to `server_time`. The previous frame's sounds and
    /// pending output are dropped.
    pub fn seek(
        &mut self,
        session: &mut ClientGameSession,
        cvars: &CvarRegistry,
        server_time: i32,
    ) -> Result<ApplyEffects, NetError> {
        let Some(reader) = self.reader.as_mut() else {
            return Ok(ApplyEffects::default());
        };
        let (first, last) = reader.current_range();
        let segment = reader.current_segment();
        let target = server_time.clamp(first, last);
        let events = reader.seek(target)?;
        // Seeking past this map's last snapshot lands on the next map's first snapshot, whose
        // server time restarted.
        let landed = if reader.current_segment() == segment {
            target
        } else {
            reader.snap_server_time().unwrap_or(target)
        };
        let effects = self.apply_events(session, cvars, events, false);
        self.pending_output = CGameOutput::default();
        self.clock.set(landed);
        Ok(effects)
    }

    /// Advances the clock for this frame (fixed video step, pause, `timedemo`, `timescale`).
    pub fn advance_clock(&mut self, real_ms: f64, timescale: f32) -> i32 {
        let step = if let Some(fixed) = self.fixed_step_ms.take() {
            self.clock.step(fixed);
            fixed
        } else if self.paused {
            0
        } else if let Some(stats) = self.timedemo.as_mut() {
            // One snapshot per frame, as fast as possible.
            stats.record_frame(real_ms);
            let next = self
                .reader
                .as_ref()
                .and_then(DemoReader::snap_server_time)
                .unwrap_or(self.clock.server_time());
            let step = span_ms(self.clock.server_time(), next);
            self.clock.set(next);
            step
        } else {
            self.clock.advance(real_ms, timescale)
        };
        self.frame_ms = step;
        step
    }
}

/// Optional VFS resources updated synchronously when a demo mounts or clears its gamestate scope.
///
/// Holds `&mut ResMut<...>` rather than `&mut T` so Bevy change detection on `MapVfsResource` and
/// `AudioVfs` is only triggered when a gamestate actually remounts the VFS.
pub struct DemoVfsTargets<'a, 'w, 's, 'wm, 'wa> {
    pub commands: &'a mut Commands<'w, 's>,
    pub vfs_slot: &'a mut Option<Arc<etgold_vfs::Vfs>>,
    pub map_vfs: Option<&'a mut ResMut<'wm, MapVfsResource>>,
    pub audio_vfs: Option<&'a mut ResMut<'wa, AudioVfs>>,
}

/// Writes [`ApplyEffects`] music and map loads; a map load mounts the demo's VFS scope (so
/// referenced `dlcache` paks activate and unrelated custom map paks are excluded), restarts the
/// load timeout, and records the request tick for the stale-map check.
pub fn emit_effects(
    effects: &mut ApplyEffects,
    demo: &mut DemoPlayback,
    stamp: EffectStamp,
    vfs: DemoVfsTargets<'_, '_, '_, '_, '_>,
    music: &mut MessageWriter<MusicCommand>,
    load_map: &mut MessageWriter<LoadMapRequest>,
) {
    for m in effects.music.drain(..) {
        music.write(m);
    }
    if let Some(gs) = effects.gamestate.take() {
        crate::net_features::sysinfo::mount_for_demo_gamestate(
            vfs.commands,
            vfs.vfs_slot,
            vfs.map_vfs.map(|r| &mut **r),
            vfs.audio_vfs.map(|r| &mut **r),
            &gs,
        );
    }
    if let Some(map) = effects.load_map.take() {
        info!(map = %map, "demo: loading map");
        demo.map_requested_tick = Some(stamp.tick);
        demo.loading_since = stamp.now_secs;
        load_map.write(LoadMapRequest { map_name: map });
    }
}

/// Ends the demo (`CL_DemoCompleted`): `timedemo` results, then back to the main menu.
/// Video / WAV capture is stopped by [`crate::demo_play::video`] when it sees the demo end.
pub fn finish_demo(
    demo: &mut DemoPlayback,
    session: &mut ClientGameSession,
    console: &mut ConsoleState,
    next_screen: &mut NextState<UiScreen>,
    reason: &str,
) {
    if let Some(stats) = demo.timedemo.as_ref() {
        let summary = stats.summary();
        if let Some(p) = stats.percentiles() {
            info!(
                demo = %demo.name,
                frames = stats.frames,
                avg_fps = format_args!("{:.1}", p.avg_fps),
                p1_low_fps = format_args!("{:.1}", p.p1_low_fps),
                min_fps = format_args!("{:.1}", p.min_fps),
                p99_frame_ms = format_args!("{:.2}", p.p99_frame_ms),
                summary = %summary,
                "timedemo complete"
            );
        } else {
            info!(
                demo = %demo.name,
                frames = stats.frames,
                summary = %summary,
                "timedemo complete"
            );
        }
        console.push_line(summary);
    }
    if !reason.is_empty() {
        console.push_line(reason.to_owned());
    }
    demo.stop(session);
    demo.exit_cleanup = true;
    next_screen.set(UiScreen::MainMenu);
}

/// `Update` (after the demo commands and loading, before the music driver): once a demo ended
/// or was preempted, stops its music, looping sounds, script speakers and decals so nothing
/// leaks into the menus or the next session, and unfreezes `cl_freezeDemo`
/// (`CL_Disconnect`: `S_StopAllSounds`, `Cvar_Set("cl_freezeDemo", "0")`). Back on a menu
/// screen the menu track resumes.
#[allow(clippy::too_many_arguments)]
pub fn demo_exit_cleanup_system(
    mut commands: Commands,
    mut demo: ResMut<DemoPlayback>,
    mut cvars: ResMut<CvarStore>,
    (session, mut map_vfs, mut audio_vfs): (
        Option<ResMut<ClientGameSession>>,
        Option<ResMut<MapVfsResource>>,
        Option<ResMut<AudioVfs>>,
    ),
    screen: Option<Res<State<UiScreen>>>,
    speakers: Option<ResMut<ScriptSpeakers>>,
    decals: Option<ResMut<crate::vfx::decals::DecalPool>>,
    mut music: MessageWriter<MusicCommand>,
    mut clear_sounds: MessageWriter<ClearLoopingSoundsEvent>,
) {
    if !demo.exit_cleanup {
        return;
    }
    demo.exit_cleanup = false;
    if let Some(mut session) = session
        && !session.is_connected()
        && session.link.phase == LinkPhase::Idle
    {
        crate::net_features::sysinfo::reset_vfs_to_unscoped(
            &mut commands,
            &mut session.vfs,
            map_vfs.as_deref_mut(),
            audio_vfs.as_deref_mut(),
        );
    }
    if let Some(mut speakers) = speakers {
        speakers.clear(&mut commands);
    }
    if let Some(mut pool) = decals {
        crate::vfx::decals::clear_decal_pool(&mut commands, &mut pool);
    }
    clear_sounds.write(ClearLoopingSoundsEvent);
    music.write(MusicCommand::Stop { fade_out_ms: 0 });
    // Ended while still on a menu (map load failure): the demo's gamestate music replaced the
    // menu track, which the music driver would not restart by itself.
    if screen.is_some_and(|s| is_menu_music_screen(*s.get())) {
        music.write(MusicCommand::Start {
            intro: MENU_MUSIC_TRACK.to_owned(),
            loop_track: MENU_MUSIC_TRACK.to_owned(),
            fade_in_ms: 0,
        });
    }
    if cvars.0.get_i32("cl_freezeDemo").unwrap_or(0) != 0 {
        let _ = cvars.0.force_set("cl_freezeDemo", "0");
    }
}

/// `PreUpdate` (after the bridge's net receive): `CL_DemoRun`.
#[allow(clippy::too_many_arguments)]
pub fn demo_advance_system(
    time: Res<Time<Real>>,
    ticks: SystemChangeTick,
    cvars: Res<CvarStore>,
    mut demo: ResMut<DemoPlayback>,
    mut session: ResMut<ClientGameSession>,
    (mut commands, mut map_vfs, mut audio_vfs): (
        Commands,
        Option<ResMut<MapVfsResource>>,
        Option<ResMut<AudioVfs>>,
    ),
    mut console: ResMut<ConsoleState>,
    mut music: MessageWriter<MusicCommand>,
    mut load_map: MessageWriter<LoadMapRequest>,
    mut next_screen: ResMut<NextState<UiScreen>>,
) {
    if !demo.active() {
        return;
    }
    let session = &mut *session;
    // A live connection (`connect`, `reconnect`, `map`) ends playback.
    if session.is_connected() || session.link.phase != LinkPhase::Idle {
        demo.stop(session);
        demo.exit_cleanup = true;
        return;
    }
    if let Some(reason) = demo.end_request.take() {
        finish_demo(&mut demo, session, &mut console, &mut next_screen, &reason);
        return;
    }
    if demo.phase != DemoPhase::Playing {
        return;
    }

    // `cl_freezeDemo` (`pausedemo`, or `toggle cl_freezeDemo` binds) holds the demo clock.
    let frozen = cvars.0.get_i32("cl_freezeDemo").unwrap_or(0) != 0;
    if demo.paused != frozen {
        demo.paused = frozen;
    }
    let timescale = cvars.0.get_f32("timescale").unwrap_or(1.0);
    demo.advance_clock(time.delta_secs_f64() * 1000.0, timescale);
    let target = demo.clock.server_time();
    let read = demo.reader.as_mut().map(|reader| {
        reader.read_until(target).map(|events| {
            // A mid-demo gamestate (map change / restart) restarts the server time.
            let new_segment = events
                .iter()
                .any(|e| matches!(e, ClientEvent::Gamestate(_)));
            let snap = reader.snap_server_time();
            let finished = !new_segment && reader.is_finished() && snap.is_none_or(|t| target >= t);
            (events, finished, snap.filter(|_| new_segment))
        })
    });
    let (events, finished, restart_at) = match read {
        None => return,
        Some(Ok(read)) => read,
        Some(Err(err)) => {
            let reason = format!("^1demo: {err}");
            finish_demo(&mut demo, session, &mut console, &mut next_screen, &reason);
            return;
        }
    };
    if let Some(t) = restart_at {
        demo.clock.set(t);
    }
    let mut effects = demo.apply_events(session, &cvars.0, events, true);
    let stamp = EffectStamp {
        tick: ticks.this_run(),
        now_secs: time.elapsed_secs_f64(),
    };
    emit_effects(
        &mut effects,
        &mut demo,
        stamp,
        DemoVfsTargets {
            commands: &mut commands,
            vfs_slot: &mut session.vfs,
            map_vfs: map_vfs.as_mut(),
            audio_vfs: audio_vfs.as_mut(),
        },
        &mut music,
        &mut load_map,
    );
    if let Some(reason) = effects.ended {
        finish_demo(&mut demo, session, &mut console, &mut next_screen, &reason);
    } else if finished {
        finish_demo(&mut demo, session, &mut console, &mut next_screen, "");
    }
}

/// `Update`: finishes loading once the renderer holds the demo's map, then starts the clock
/// at the first snapshot.
#[allow(clippy::too_many_arguments)]
pub fn demo_loading_system(
    time: Res<Time<Real>>,
    ticks: SystemChangeTick,
    cvars: Res<CvarStore>,
    loaded: Res<LoadedMapAssets>,
    mut demo: ResMut<DemoPlayback>,
    mut session: ResMut<ClientGameSession>,
    (mut commands, mut map_vfs, mut audio_vfs): (
        Commands,
        Option<ResMut<MapVfsResource>>,
        Option<ResMut<AudioVfs>>,
    ),
    mut console: ResMut<ConsoleState>,
    mut music: MessageWriter<MusicCommand>,
    mut load_map: MessageWriter<LoadMapRequest>,
    mut next_screen: ResMut<NextState<UiScreen>>,
) {
    let DemoPhase::Loading { map } = &demo.phase else {
        return;
    };
    let map = map.clone();
    let session = &mut *session;
    // Only a load made for this request: a same-name map already resident (local `map`, a
    // previous connection or demo) may come from another VFS mount.
    let ready = loaded
        .bsp
        .as_ref()
        .filter(|_| loaded_map_is_current(&loaded, &map, demo.map_requested_tick));
    let Some(bsp) = ready else {
        if time.elapsed_secs_f64() - demo.loading_since > DEMO_MAP_LOAD_TIMEOUT_SECS {
            let reason = format!("^1demo: could not load map {map} (missing .pk3?)");
            finish_demo(&mut demo, session, &mut console, &mut next_screen, &reason);
        }
        return;
    };
    // #261: demos of vanilla 2.60b servers predict / trace against the vanilla patch planes.
    let vanilla_patches = etgold_physics::vanilla_patch_planes_for_server(
        demo.reader
            .as_ref()
            .and_then(|r| r.gamestate())
            .and_then(|gs| gs.configstrings.get(&1))
            .map_or("", String::as_str),
    );
    demo.clipmap = Some(Arc::new(ClipMap::from_bsp_for_server(bsp, vanilla_patches)));
    // Tanks / trucks on spline paths and named locations, as for live play.
    load_cgame_map_entities(&mut session.cgame, session.vfs.as_deref(), bsp, &map);
    demo.phase = DemoPhase::Playing;

    // Load up to the first snapshot and start the clock there.
    let Some(reader) = demo.reader.as_mut() else {
        return;
    };
    let events = reader.read_until(i32::MIN).unwrap_or_default();
    let start = reader.snap_server_time();
    let mut effects = demo.apply_events(session, &cvars.0, events, true);
    let stamp = EffectStamp {
        tick: ticks.this_run(),
        now_secs: time.elapsed_secs_f64(),
    };
    emit_effects(
        &mut effects,
        &mut demo,
        stamp,
        DemoVfsTargets {
            commands: &mut commands,
            vfs_slot: &mut session.vfs,
            map_vfs: map_vfs.as_mut(),
            audio_vfs: audio_vfs.as_mut(),
        },
        &mut music,
        &mut load_map,
    );
    match start {
        Some(t) => demo.clock.set(t),
        None => {
            finish_demo(
                &mut demo,
                session,
                &mut console,
                &mut next_screen,
                "^1demo: no snapshots",
            );
            return;
        }
    }
    info!(demo = %demo.name, "demo: playing");
    next_screen.set(UiScreen::InGame);
}

/// `PostUpdate` (after the bridge's net frame, before output routing): one cgame frame at the
/// demo clock into [`LiveFrame`], with the viewport and cgame cvars synced as for live play.
pub fn demo_frame_system(
    cvars: Res<CvarStore>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut demo: ResMut<DemoPlayback>,
    mut session: ResMut<ClientGameSession>,
    mut frame: ResMut<LiveFrame>,
) {
    if demo.phase != DemoPhase::Playing {
        return;
    }
    let Some(clipmap) = demo.clipmap.clone() else {
        return;
    };
    // `cgs.glconfig.vidWidth/Height` for the Hor+ FOV, then `CG_UpdateCvars`.
    if let Ok(window) = windows.single() {
        session.cgame.set_viewport(
            window.physical_width() as f32,
            window.physical_height() as f32,
        );
    }
    let cvar_gen = cvars.0.generation();
    let reg = &cvars.0;
    // `cg_uinfo` only matters to a server; nothing is sent during playback.
    let _ = session.cgame.update_cvars_if_changed(cvar_gen, |name| {
        if name.eq_ignore_ascii_case("cg_nopredict") {
            Some("1")
        } else {
            reg.get_str(name)
        }
    });
    let sub_ms = demo.clock.sub_ms();
    let input = CGameFrameInput {
        cg_time_ms: demo.clock.server_time(),
        sub_ms,
        dt_sec: demo.frame_ms as f32 / 1000.0,
        look_delta_deg: glam::Vec2::ZERO,
        base_fov_deg: cvars.0.get_f32("cg_fov").unwrap_or(90.0),
        ..CGameFrameInput::default()
    };
    if demo.pending_output.is_empty() {
        let out = &mut frame.output;
        if let Err(err) = session.cgame.tick_frame_into(&clipmap, input, out) {
            out.clear();
            debug!(%err, "demo: cgame frame failed");
        }
    } else {
        let mut out = std::mem::take(&mut demo.pending_output);
        let mut tmp = std::mem::take(&mut frame.output);
        match session.cgame.tick_frame_into(&clipmap, input, &mut tmp) {
            Ok(()) => out.extend(tmp),
            Err(err) => debug!(%err, "demo: cgame frame failed"),
        }
        frame.output = out;
    }
    // Nothing is sent during playback.
    let out = &mut frame.output;
    out.client_commands.clear();
    if demo.freecam {
        out.render
            .retain(|ev| !matches!(ev, CGameRenderEvent::CameraUpdate { .. }));
    }
    frame.active = true;
    frame.cg_time_ms = demo.clock.server_time();
    frame.cg_time_sub_ms = sub_ms;
    frame.local_client_num = session.cgame.state.local_client_num;
    frame.interrupted = false;
}

/// `PostUpdate` (after the live camera sync): hands the camera to the [`FreeCamController`]
/// while the demo `freecam` is on.
pub fn demo_freecam_system(
    mut demo: ResMut<DemoPlayback>,
    mut cameras: Query<(&Transform, &mut FreeCamController), With<Camera3d>>,
) {
    if !demo.active() || !demo.freecam {
        return;
    }
    let toggled = std::mem::take(&mut demo.freecam_toggled);
    for (transform, mut controller) in &mut cameras {
        if toggled {
            controller.sync_angles_from_transform(transform);
        }
        controller.enabled = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timescale_is_clamped() {
        assert_eq!(clamp_timescale(1.0), 1.0);
        assert_eq!(clamp_timescale(-3.0), 0.0);
        assert_eq!(clamp_timescale(1e9), MAX_TIMESCALE);
        assert_eq!(clamp_timescale(f32::NAN), 1.0);
        assert_eq!(clamp_timescale(f32::INFINITY), 1.0);
    }

    #[test]
    fn clock_carries_fractions_and_scales() {
        let mut clock = DemoClock::default();
        clock.set(1000);
        // 60 frames of 16.666 ms at timescale 1 add up to one second.
        let total: i32 = (0..60).map(|_| clock.advance(1000.0 / 60.0, 1.0)).sum();
        assert!((999..=1000).contains(&total), "{total}");
        assert_eq!(clock.server_time(), 1000 + total);
        // Half speed, paused, and negative timescale.
        let t = clock.server_time();
        assert_eq!(clock.advance(100.0, 0.5), 50);
        assert_eq!(clock.advance(100.0, 0.0), 0);
        assert_eq!(clock.advance(100.0, -2.0), 0);
        assert_eq!(clock.server_time(), t + 50);
        clock.step(17);
        assert_eq!(clock.server_time(), t + 67);
    }

    #[test]
    fn fixed_steps_and_pause_drive_the_clock() {
        let mut demo = DemoPlayback::default();
        demo.clock.set(5000);
        demo.fixed_step_ms = Some(17);
        assert_eq!(
            demo.advance_clock(1000.0, 1.0),
            17,
            "video steps ignore real time"
        );
        assert_eq!(demo.fixed_step_ms, None);
        demo.paused = true;
        assert_eq!(demo.advance_clock(1000.0, 1.0), 0);
        demo.paused = false;
        assert_eq!(demo.advance_clock(10.0, 2.0), 20);
        assert_eq!(demo.clock.server_time(), 5037);
    }

    #[test]
    fn timedemo_stats_computes_avg_min_p1_low_and_p99_percentiles() {
        let mut stats = TimedemoStats::new(Instant::now());
        assert_eq!(stats.percentiles(), None);

        // Non-finite and non-positive timings increment frame count but never corrupt percentiles.
        stats.record_frame(0.0);
        stats.record_frame(-5.0);
        stats.record_frame(f64::NAN);
        stats.record_frame(f64::INFINITY);
        assert_eq!(stats.frames, 4);
        assert_eq!(stats.percentiles(), None);

        // 100-frame benchmark: 98 frames at 10.0 ms (100 FPS), 1 at 20.0 ms, 1 spike at 25.0 ms.
        let mut bench = TimedemoStats::new(Instant::now());
        for _ in 0..98 {
            bench.record_frame(10.0);
        }
        bench.record_frame(20.0);
        bench.record_frame(25.0);

        let p = bench.percentiles().expect("percentiles");
        // Mean frame time: (980 + 20 + 25) / 100 = 10.25 ms -> avg_fps = 1000 / 10.25.
        assert!((p.avg_frame_ms - 10.25).abs() < 1e-9);
        assert!((p.avg_fps - (1000.0 / 10.25)).abs() < 1e-6);
        // Worst frame = 25.0 ms -> min_fps = 40.0 FPS.
        assert!((p.max_frame_ms - 25.0).abs() < 1e-9);
        assert!((p.min_fps - 40.0).abs() < 1e-6);
        // Slowest 1% of 100 frames is the single 25.0 ms frame -> p1_low_fps = 40.0 FPS.
        assert!((p.p1_low_fps - 40.0).abs() < 1e-6);
        // Nearest-rank p99 of 100 frames is index 98 (0-based) = 20.0 ms.
        assert!((p.p99_frame_ms - 20.0).abs() < 1e-9);
        assert!(p.min_fps <= p.p1_low_fps && p.p1_low_fps <= p.avg_fps);

        // Direct accessors and summary line include percentile metrics.
        assert_eq!(bench.min_fps(), Some(p.min_fps));
        assert_eq!(bench.avg_fps(), Some(p.avg_fps));
        assert_eq!(bench.p1_low_fps(), Some(p.p1_low_fps));
        assert_eq!(bench.p99_frame_ms(), Some(p.p99_frame_ms));
        let summary = bench.summary();
        assert!(summary.contains("1% low 40.0"), "{summary}");
        assert!(summary.contains("min 40.0"), "{summary}");
        assert!(summary.contains("p99 20.00 ms"), "{summary}");

        // 200 frames: slowest 1% averages the slowest 2 frames (20.0 ms and 40.0 ms -> 30.0 ms).
        let mut bench200 = TimedemoStats::new(Instant::now());
        for _ in 0..198 {
            bench200.record_frame(10.0);
        }
        bench200.record_frame(20.0);
        bench200.record_frame(40.0);
        let p2 = bench200.percentiles().expect("percentiles");
        assert!((p2.min_fps - 25.0).abs() < 1e-6);
        assert!((p2.p1_low_fps - (1000.0 / 30.0)).abs() < 1e-6);
        assert!(p2.min_fps < p2.p1_low_fps && p2.p1_low_fps < p2.avg_fps);

        // `DemoPlayback::advance_clock` records real_ms when timedemo is active.
        let mut demo = DemoPlayback {
            timedemo: Some(TimedemoStats::new(Instant::now())),
            ..DemoPlayback::default()
        };
        demo.advance_clock(16.0, 1.0);
        demo.advance_clock(20.0, 1.0);
        let td = demo.timedemo.as_ref().expect("timedemo");
        assert_eq!(td.frames, 2);
        assert_eq!(td.frame_times_ms, vec![16.0, 20.0]);
    }
}
