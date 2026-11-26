//! HUD timers and readouts (Issue #93; ET:Legacy `cg_draw_hud.c` `CG_DrawSpawnTimer`,
//! `CG_DrawRespawnTimer`, `CG_DrawLocalTime`, `CG_DrawSpeed`, `CG_DrawFPS`, `CG_DrawLagometer`,
//! `CG_DrawLivesLeft`, `CG_DrawDemoMessage`; `cg_draw.c` `CG_DrawWarmup`; console commands
//! `timerSet`, `timerReset` / `resetTimer`, `sharetimer[_buddy][NL]`, `resetmaxspeed`):
//!
//! * enemy spawn timer (`cg_spawnTimer_set` / `cg_spawnTimer_period`) wrapping every period,
//! * own / enemy reinforcement time with a warning colour in the last seconds,
//! * warmup title and countdown,
//! * FPS, speed (`cg_drawUnit`: ups / km/h / mph, with max), UTC clock, ping, snapshot,
//!   lives left, a classic 2D lagometer (`cg_lagometer`) and the demo recording indicator.

use std::collections::VecDeque;
use std::fmt::Write as _;

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags, EtColor, parse_color_spans};

use crate::cmd::{CmdContext, CommandRegistry, LocalCommandEvent};
use crate::input::ConsoleCommandEvent;
use crate::ui::console::ConsolePrintEvent;
use crate::ui::hud::{HudAnchor, HudRoot, spawn_quake_text};
use crate::ui::hud_layout::{HudComponentTag, HudLayout};
use crate::ui::state::{CvarStore, HudViewModel, NetGraphHistory, NetGraphSample, Team, UiScreen};
use crate::ui::theme::{self, HUD_BG, HUD_BORDER};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

/// `SPEED_US_TO_KPH`.
pub const SPEED_US_TO_KPH: f32 = 15.58;
/// `SPEED_US_TO_MPH`.
pub const SPEED_US_TO_MPH: f32 = 23.44;
/// Lagometer columns.
const LAG_COLUMNS: usize = 48;
const TS_READOUT: f32 = 0.19;

/// `CG_SpawnTimerText`: seconds until the enemy spawns, wrapping every `period_s`, counted from
/// the `timerSet` moment `set_ms` (both relative to `cgs.levelStartTime`). `None` when unset.
#[must_use]
pub fn spawn_timer_secs(
    time_limit_ms: i32,
    elapsed_ms: i32,
    set_ms: i32,
    period_s: i32,
) -> Option<i32> {
    if set_ms < 0 || period_s <= 0 {
        return None;
    }
    let seconds = (time_limit_ms - elapsed_ms) / 1000;
    let seconds_then = (time_limit_ms - set_ms) / 1000;
    Some(period_s + (seconds - seconds_then) % period_s)
}

/// `CG_ShareTimer_f`: the `say_team` / `say_buddy` command sharing the enemy spawn timer.
/// `template` is `cg_sharetimerText` (or the command arguments) with `${nextspawn}` and
/// `${enemylimbotime}` placeholders.
#[must_use]
pub fn sharetimer_command(
    round_remaining_ms: i32,
    spawn_timer: i32,
    enemy_limbo_s: i32,
    template: &str,
    buddy: bool,
    no_location: bool,
) -> String {
    let round_sec = (round_remaining_ms / 1000) % 60;
    let next_spawn = (round_sec - spawn_timer).rem_euclid(60);
    let cmd = if buddy { "say_buddy" } else { "say_team" };
    let nol = if no_location { "[nol]" } else { "" };
    let text = if template.trim().is_empty() {
        format!("Enemy spawns every {enemy_limbo_s:02} seconds: next at {next_spawn:02}")
    } else {
        template
            .replace("${nextspawn}", &format!("{next_spawn:02}"))
            .replace("${enemylimbotime}", &format!("{enemy_limbo_s:02}"))
    };
    format!("{cmd} {nol}{text}")
}

/// Formats `CG_DrawSpeed` text for `cg_drawUnit` (`0` ups, `1` km/h, `2` mph) into `out`.
pub fn format_speed_into(out: &mut String, speed_ups: f32, max_ups: f32, unit: i32) {
    let (div, label) = match unit {
        1 => (SPEED_US_TO_KPH, "KPH"),
        2 => (SPEED_US_TO_MPH, "MPH"),
        _ => (1.0, "UPS"),
    };
    let _ = write!(
        out,
        "{:.1} {label}\n{:.1} MAX",
        speed_ups / div,
        max_ups / div
    );
}

/// `CG_DrawSpeed` text for `cg_drawUnit` (`0` ups, `1` km/h, `2` mph).
#[must_use]
pub fn format_speed(speed_ups: f32, max_ups: f32, unit: i32) -> String {
    let mut out = String::new();
    format_speed_into(&mut out, speed_ups, max_ups, unit);
    out
}

/// Reinforcement text colour: red in the last `warn_s` seconds, team colour otherwise.
#[must_use]
pub const fn reinforce_color_code(secs: u32, warn_s: u32, team: Team) -> char {
    if secs <= warn_s {
        '1'
    } else {
        match team {
            Team::Axis => '1',
            Team::Allies => '4',
            Team::Spectator => '7',
        }
    }
}

/// Formats `hh:mm:ss` of a UNIX time (UTC; no time zone database is bundled) into `out`.
pub fn format_clock_utc_into(out: &mut String, unix_secs: u64) {
    let s = unix_secs % 86_400;
    let _ = write!(out, "{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
}

/// `hh:mm:ss` of a UNIX time (UTC; no time zone database is bundled).
#[must_use]
pub fn format_clock_utc(unix_secs: u64) -> String {
    let mut out = String::new();
    format_clock_utc_into(&mut out, unix_secs);
    out
}

/// Lagometer column heights (fractions of the box): `(frame, snapshot)` where `frame > 0` is
/// extrapolation (yellow, up) and `< 0` interpolation (blue, down), and `snapshot` is
/// `Some(ping fraction)` or `None` for a dropped snapshot (red).
#[must_use]
pub fn lagometer_column(frame_offset_ms: i32, ping_ms: f32, loss_pct: f32) -> (f32, Option<f32>) {
    let frame = (frame_offset_ms as f32 / 50.0).clamp(-1.0, 1.0);
    let snap = (loss_pct <= 0.0).then(|| (ping_ms / 300.0).clamp(0.0, 1.0));
    (frame, snap)
}

/// Timer / readout cvars (ET:Legacy names; HUD-editor-only readouts exposed as `cg_draw*`).
pub fn register_timer_cvars(cvars: &mut CvarStore) {
    let reg = &mut cvars.0;
    let _ = reg.register_i32("cg_spawnTimer_set", -1, CvarFlags::TEMP);
    let _ = reg.register_i32("cg_spawnTimer_period", 0, CvarFlags::TEMP);
    let _ = reg.register("cg_sharetimerText", "", CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawUnit", 0, CvarFlags::ARCHIVE);
    // Disabled by default: the right-side `roundtimer` already shows the reinforcement
    // countdown (#321).
    let _ = reg.register_i32("cg_drawReinforcementTime", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawFPS", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawSpeed", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawTime", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawPing", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawSnapshot", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_drawLivesLeft", 1, CvarFlags::ARCHIVE);
}

/// Console commands dispatched to [`handle_timer_commands_system`].
pub const TIMER_COMMANDS: &[(&str, &str)] = &[
    (
        "timerSet",
        "Starts the enemy spawn timer: timerSet [1-60] (no argument disables it).",
    ),
    ("timerReset", "Restarts the enemy spawn timer now."),
    ("resetTimer", "Restarts the enemy spawn timer now (ETPro)."),
    ("sharetimer", "Shares the enemy spawn timer with the team."),
    (
        "sharetimer_buddy",
        "Shares the enemy spawn timer with the fireteam.",
    ),
    (
        "sharetimerNL",
        "Shares the enemy spawn timer with the team (no location).",
    ),
    (
        "sharetimer_buddyNL",
        "Shares the enemy spawn timer with the fireteam (no location).",
    ),
    ("resetmaxspeed", "Resets the speed meter maximum."),
];

fn dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// HUD timers, readouts, lagometer and timer commands.
pub struct HudTimersPlugin;

impl Plugin for HudTimersPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_timer_cvars(&mut cvars);
        }
        app.init_resource::<SpeedMeter>()
            .add_systems(
                Startup,
                (
                    register_timer_commands_system,
                    spawn_timer_readouts_system.after(crate::ui::hud::spawn_hud_system),
                ),
            )
            .add_systems(
                Update,
                (
                    handle_timer_commands_system.after(crate::cmd::CmdSystems::Execute),
                    update_timer_readouts_system.before(crate::ui::hud::layout_hud_system),
                    update_lagometer_system,
                ),
            );
    }
}

fn register_timer_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    let Some(mut registry) = registry else {
        return;
    };
    for (name, desc) in TIMER_COMMANDS {
        registry.add(name, desc, dispatch_local);
    }
}

/// `CG_DrawSpeed` sampling (every 100 ms) and maximum (`resetmaxspeed`).
#[derive(Resource, Debug, Default)]
pub struct SpeedMeter {
    /// Displayed speed (ups).
    pub speed: f32,
    /// Highest speed (ups).
    pub max: f32,
    last_sample_ms: f64,
}

/// `timerSet`, `timerReset` / `resetTimer`, `sharetimer*`, `resetmaxspeed`.
fn handle_timer_commands_system(
    mut events: MessageReader<LocalCommandEvent>,
    hud: Res<HudViewModel>,
    mut cvars: ResMut<CvarStore>,
    mut speed: ResMut<SpeedMeter>,
    mut print: MessageWriter<ConsolePrintEvent>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    for ev in events.read() {
        let name = ev.name();
        let fb = &hud.feedback;
        match name.as_str() {
            "timerset" | "timerreset" | "resettimer" if !fb.playing => {
                print.write(ConsolePrintEvent(
                    "You may only use this command during the match.".to_owned(),
                ));
            }
            "timerset" => match ev.0.argc() {
                1 => {
                    let _ = cvars.0.set_i32("cg_spawnTimer_set", -1);
                }
                2 => {
                    let period = ev.0.argv(1).trim().parse::<i32>().unwrap_or(0);
                    if period == 0 {
                        let _ = cvars.0.set_i32("cg_spawnTimer_period", 0);
                    } else if !(1..=60).contains(&period) {
                        print.write(ConsolePrintEvent(
                            "Argument must be a number between 1 and 60 - no argument will disable the spawn timer.".to_owned(),
                        ));
                    } else {
                        let _ = cvars.0.set_i32("cg_spawnTimer_period", period);
                        let _ = cvars.0.set_i32("cg_spawnTimer_set", fb.level_elapsed_ms);
                    }
                }
                _ => {
                    print.write(ConsolePrintEvent("Usage: timerSet [seconds]".to_owned()));
                }
            },
            "timerreset" | "resettimer" => {
                let _ = cvars.0.set_i32("cg_spawnTimer_period", 0);
                let _ = cvars.0.set_i32("cg_spawnTimer_set", fb.level_elapsed_ms);
            }
            "sharetimer" | "sharetimer_buddy" | "sharetimernl" | "sharetimer_buddynl" => {
                let Some(timer) = current_spawn_timer(&hud, &cvars) else {
                    continue;
                };
                let configured = cvars
                    .0
                    .get_str("cg_sharetimerText")
                    .unwrap_or("")
                    .to_owned();
                let template = if configured.is_empty() {
                    ev.0.args_from(1)
                } else {
                    configured
                };
                let remaining = if fb.time_limit_ms > 0 {
                    fb.time_limit_ms - fb.level_elapsed_ms
                } else {
                    -fb.level_elapsed_ms
                };
                commands.write(ConsoleCommandEvent(sharetimer_command(
                    remaining,
                    timer,
                    fb.enemy_limbo_secs as i32,
                    &template,
                    name.starts_with("sharetimer_buddy"),
                    name.ends_with("nl"),
                )));
            }
            "resetmaxspeed" => speed.max = 0.0,
            _ => {}
        }
    }
}

/// Current enemy spawn timer value (`period` defaults to the enemy `limbotime`).
fn current_spawn_timer(hud: &HudViewModel, cvars: &CvarStore) -> Option<i32> {
    let fb = &hud.feedback;
    if !fb.playing || hud.team == Team::Spectator {
        return None;
    }
    let set = cvars.0.get_i32("cg_spawnTimer_set").unwrap_or(-1);
    let period = cvars
        .0
        .get_i32("cg_spawnTimer_period")
        .filter(|p| *p > 0)
        .unwrap_or(fb.enemy_limbo_secs as i32);
    spawn_timer_secs(fb.time_limit_ms, fb.level_elapsed_ms, set, period)
}

#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
enum Readout {
    SpawnTimer,
    Reinforcement,
    WarmupTitle,
    WarmupText,
    LocalTime,
    Fps,
    Ping,
    Speed,
    Snapshot,
    LivesLeft,
    Demo,
}

impl Readout {
    /// ET:Legacy default component rectangles (`CG_setDefaultHudValues`).
    const fn rect(self) -> VRect {
        match self {
            Self::SpawnTimer => VRect::new(580.0, 420.0, 57.0, 14.0),
            Self::Reinforcement => VRect::new(286.0, 3.0, 68.0, 14.0),
            Self::WarmupTitle => VRect::new(109.0, 120.0, 422.0, 24.0),
            Self::WarmupText => VRect::new(109.0, 310.0, 422.0, 39.0),
            Self::LocalTime => VRect::new(580.0, 184.0, 57.0, 14.0),
            Self::Fps => VRect::new(580.0, 200.0, 57.0, 14.0),
            Self::Ping => VRect::new(580.0, 216.0, 57.0, 14.0),
            Self::Speed => VRect::new(580.0, 289.0, 57.0, 24.0),
            Self::Snapshot => VRect::new(580.0, 315.0, 57.0, 28.0),
            Self::LivesLeft => VRect::new(4.0, 360.0, 48.0, 24.0),
            Self::Demo => VRect::new(10.0, 0.0, 120.0, 10.0),
        }
    }

    /// HUD component name (`hud_layout`).
    const fn component(self) -> &'static str {
        match self {
            Self::SpawnTimer => "spawntimer",
            Self::Reinforcement => "reinforcement",
            Self::WarmupTitle => "warmuptitle",
            Self::WarmupText => "warmuptext",
            Self::LocalTime => "localtime",
            Self::Fps => "fps",
            Self::Ping => "ping",
            Self::Speed => "speed",
            Self::Snapshot => "snapshot",
            Self::LivesLeft => "livesleft",
            Self::Demo => "demotext",
        }
    }

    const fn boxed(self) -> bool {
        !matches!(
            self,
            Self::WarmupTitle
                | Self::WarmupText
                | Self::Reinforcement
                | Self::LivesLeft
                | Self::Demo
        )
    }

    const fn textscale(self) -> f32 {
        match self {
            Self::WarmupTitle => 0.35,
            Self::WarmupText => 0.25,
            Self::Demo => 0.18,
            _ => TS_READOUT,
        }
    }
}

#[derive(Component, Default)]
struct ReadoutText(String);

#[derive(Component)]
struct LagometerRoot;

#[derive(Component, Clone, Copy)]
struct LagBar {
    column: usize,
    snapshot: bool,
}

/// `lagometer` (below the ping readout).
const LAGOMETER_RECT: VRect = VRect::new(580.0, 232.0, 57.0, 57.0);

fn spawn_timer_readouts_system(mut commands: Commands, root: Query<Entity, With<HudRoot>>) {
    let Ok(root) = root.single() else {
        return;
    };
    commands.entity(root).with_children(|hud| {
        for readout in [
            Readout::SpawnTimer,
            Readout::Reinforcement,
            Readout::WarmupTitle,
            Readout::WarmupText,
            Readout::LocalTime,
            Readout::Fps,
            Readout::Ping,
            Readout::Speed,
            Readout::Snapshot,
            Readout::LivesLeft,
            Readout::Demo,
        ] {
            let mut e = hud.spawn((
                readout,
                ReadoutText::default(),
                HudComponentTag::placement_only(readout.component(), readout.rect()),
                HudAnchor::auto(readout.rect()),
                Node {
                    position_type: PositionType::Absolute,
                    flex_direction: FlexDirection::Column,
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border: UiRect::all(Val::Px(1.0)),
                    display: Display::None,
                    ..default()
                },
            ));
            if readout.boxed() {
                e.insert((BackgroundColor(HUD_BG), BorderColor::all(HUD_BORDER)));
            }
        }
        hud.spawn((
            LagometerRoot,
            HudComponentTag::placement_only("lagometer", LAGOMETER_RECT),
            HudAnchor::auto(LAGOMETER_RECT),
            Node {
                position_type: PositionType::Absolute,
                border: UiRect::all(Val::Px(1.0)),
                display: Display::None,
                ..default()
            },
            BackgroundColor(HUD_BG),
            BorderColor::all(HUD_BORDER),
        ))
        .with_children(|lag| {
            let w = 100.0 / LAG_COLUMNS as f32;
            for column in 0..LAG_COLUMNS {
                for snapshot in [false, true] {
                    // Fixed node spanning the bar's half of the graph; the drawn extent is a
                    // `UiTransform` (see `lag_bar_transform`), so scrolling never relayouts.
                    lag.spawn((
                        LagBar { column, snapshot },
                        Node {
                            position_type: PositionType::Absolute,
                            left: Val::Percent(column as f32 * w),
                            top: Val::Percent(if snapshot { 50.0 } else { 0.0 }),
                            width: Val::Percent(w),
                            height: Val::Percent(50.0),
                            ..default()
                        },
                        lag_bar_transform(0.0, 0.0, 0.0),
                        BackgroundColor(Color::NONE),
                    ));
                }
            }
        });
    });
}

fn try_update_quake_lines_in_place(
    root: Entity,
    text: &str,
    children_q: &Query<&Children>,
    spans_q: &mut Query<(&mut TextSpan, &mut TextColor)>,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let Ok(line_children) = children_q.get(root) else {
        return false;
    };
    let line_entities: &[Entity] = line_children;
    if text.split('\n').count() != line_entities.len() {
        return false;
    }
    // Single pass: each line's colour spans are parsed once. On a structure mismatch the caller
    // respawns every line, so spans already updated here are simply replaced.
    for (line, &line_ent) in text.split('\n').zip(line_entities) {
        let Ok(span_children) = children_q.get(line_ent) else {
            return false;
        };
        let span_entities: &[Entity] = span_children;
        let parsed = parse_color_spans(line);
        if span_entities.len() != parsed.len()
            || !span_entities.iter().all(|e| spans_q.contains(*e))
        {
            return false;
        }
        for (&span_ent, span) in span_entities.iter().zip(parsed) {
            if let Ok((mut text_span, mut text_color)) = spans_q.get_mut(span_ent) {
                if text_span.0 != span.text {
                    text_span.0 = span.text;
                }
                let color = if span.color == EtColor::WHITE {
                    theme::TEXT_PARCHMENT
                } else {
                    theme::et_color_to_bevy(span.color)
                };
                if text_color.0 != color {
                    text_color.0 = color;
                }
            }
        }
    }
    true
}

/// `cg_drawFPS` readout refresh period (~5 Hz): the averaged value is re-shaped at most this
/// often instead of every frame.
const FPS_REFRESH_MS: f64 = 200.0;

/// Throttled `cg_drawFPS` value.
#[derive(Default)]
struct FpsReadout {
    last_ms: f64,
    fps: Option<f32>,
}

/// Cached HUD timer/readout cvars, refreshed only when `CvarRegistry::generation` changes.
#[derive(Default)]
struct TimerCvarCache {
    generation: Option<u64>,
    spawn_timer_set: i32,
    spawn_timer_period: i32,
    warn_secs: u32,
    draw_reinforcement: bool,
    draw_time: bool,
    draw_fps: bool,
    draw_ping: bool,
    draw_speed: bool,
    draw_unit: i32,
    draw_snapshot: bool,
    draw_lives_left: bool,
}

impl TimerCvarCache {
    fn refresh(&mut self, reg: &etgold_cvar::CvarRegistry) {
        let generation = reg.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        let on = |name: &str, d: i32| reg.get_i32(name).unwrap_or(d) != 0;
        self.spawn_timer_set = reg.get_i32("cg_spawnTimer_set").unwrap_or(-1);
        self.spawn_timer_period = reg.get_i32("cg_spawnTimer_period").unwrap_or(0);
        self.warn_secs = reg
            .get_i32("cg_reinforceWarningTime")
            .filter(|w| *w > 0)
            .unwrap_or(5)
            .unsigned_abs();
        self.draw_reinforcement = on("cg_drawReinforcementTime", 0);
        self.draw_time = on("cg_drawTime", 0);
        self.draw_fps = on("cg_drawFPS", 0);
        self.draw_ping = on("cg_drawPing", 0);
        self.draw_speed = on("cg_drawSpeed", 0);
        self.draw_unit = reg.get_i32("cg_drawUnit").unwrap_or(0);
        self.draw_snapshot = on("cg_drawSnapshot", 0);
        self.draw_lives_left = on("cg_drawLivesLeft", 1);
    }
}

#[allow(clippy::too_many_arguments)]
fn update_timer_readouts_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    mut speed: ResMut<SpeedMeter>,
    demo: Option<Res<crate::net_features::DemoRecordingState>>,
    layout: Option<Res<HudLayout>>,
    mut frame_times: Local<VecDeque<f32>>,
    mut fps_readout: Local<FpsReadout>,
    mut scratch: Local<String>,
    mut cvar_cache: Local<TimerCvarCache>,
    mut readouts: Query<(Entity, &Readout, &mut ReadoutText, &mut Node)>,
    children_q: Query<&Children>,
    mut spans_q: Query<(&mut TextSpan, &mut TextColor)>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let flags = &mut *cvar_cache;
    flags.refresh(&cvars.0);
    let fb = &hud.feedback;
    let now_ms = time.elapsed_secs_f64() * 1000.0;

    // `CG_DrawFPS` (average over `FPS_FRAMES`).
    frame_times.push_back(time.delta_secs());
    while frame_times.len() > 20 {
        frame_times.pop_front();
    }
    let avg = frame_times.iter().sum::<f32>() / frame_times.len().max(1) as f32;
    if avg <= 0.0 {
        fps_readout.fps = None;
    } else if fps_readout.fps.is_none() || now_ms - fps_readout.last_ms >= FPS_REFRESH_MS {
        fps_readout.fps = Some(1.0 / avg);
        fps_readout.last_ms = now_ms;
    }
    // `CG_DrawSpeed` samples every 100 ms.
    if now_ms > speed.last_sample_ms + 100.0
        && (speed.speed != fb.speed_ups || fb.speed_ups > speed.max)
    {
        speed.speed = fb.speed_ups;
        speed.max = speed.max.max(fb.speed_ups);
        speed.last_sample_ms = now_ms;
    }
    let in_game = hud.team != Team::Spectator;
    let spawn_timer = if fb.playing && in_game {
        let period = if flags.spawn_timer_period > 0 {
            flags.spawn_timer_period
        } else {
            fb.enemy_limbo_secs as i32
        };
        spawn_timer_secs(
            fb.time_limit_ms,
            fb.level_elapsed_ms,
            flags.spawn_timer_set,
            period,
        )
    } else {
        None
    };

    // Readouts are formatted into a reused scratch buffer; only a changed string touches the
    // text entities (and re-shapes).
    let text = &mut *scratch;
    for (entity, readout, mut cache, mut node) in &mut readouts {
        text.clear();
        let has_text = match readout {
            Readout::SpawnTimer => spawn_timer.is_some_and(|s| write!(text, "^1{s}").is_ok()),
            Readout::Reinforcement => {
                in_game
                    && fb.playing
                    && flags.draw_reinforcement
                    && write!(
                        text,
                        "^{}{}^7 / ^9{}",
                        reinforce_color_code(hud.reinforce_secs, flags.warn_secs, hud.team),
                        hud.reinforce_secs,
                        fb.enemy_reinforce_secs
                    )
                    .is_ok()
            }
            Readout::WarmupTitle => fb.warmup && write!(text, "^3WARMUP").is_ok(),
            Readout::WarmupText => match (fb.warmup, fb.warmup_countdown_secs) {
                (true, Some(secs)) => write!(text, "^3Match begins in: ^1{secs}").is_ok(),
                (true, None) => write!(text, "^7Waiting for players to ready up").is_ok(),
                _ => false,
            },
            Readout::LocalTime => {
                if flags.draw_time {
                    let secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    text.push_str("^7");
                    format_clock_utc_into(text, secs);
                    true
                } else {
                    false
                }
            }
            Readout::Fps => {
                flags.draw_fps
                    && fps_readout
                        .fps
                        .is_some_and(|fps| write!(text, "^7{fps:.0} FPS").is_ok())
            }
            Readout::Ping => {
                flags.draw_ping
                    && match fb.ping_ms {
                        Some(p) => write!(text, "^7{p} MS").is_ok(),
                        None => write!(text, "^7- MS").is_ok(),
                    }
            }
            Readout::Speed => {
                if flags.draw_speed {
                    text.push_str("^7");
                    format_speed_into(text, speed.speed, speed.max, flags.draw_unit);
                    true
                } else {
                    false
                }
            }
            Readout::Snapshot => {
                flags.draw_snapshot
                    && write!(
                        text,
                        "^7time:{}\nping:{}",
                        fb.snapshot_time_ms,
                        fb.ping_ms.unwrap_or(0)
                    )
                    .is_ok()
            }
            Readout::LivesLeft => {
                flags.draw_lives_left
                    && in_game
                    && fb
                        .lives_left
                        .is_some_and(|l| write!(text, "^3LIVES ^7{l}").is_ok())
            }
            Readout::Demo => demo
                .as_ref()
                .and_then(|d| d.hud_text())
                .is_some_and(|t| write!(text, "^1{t}").is_ok()),
        };
        if !has_text {
            text.clear();
        }
        let shown = layout.as_ref().is_none_or(|l| l.draws(readout.component()));
        let display = if has_text && shown {
            Display::Flex
        } else {
            Display::None
        };
        if node.display != display {
            node.display = display;
        }
        if cache.0 != *text {
            if text.is_empty() {
                if children_q.get(entity).is_ok() {
                    commands.entity(entity).despawn_related::<Children>();
                }
            } else if !try_update_quake_lines_in_place(entity, text, &children_q, &mut spans_q) {
                commands.entity(entity).despawn_related::<Children>();
                let px = et_textscale_to_virtual_px(readout.textscale());
                commands.entity(entity).with_children(|p| {
                    for line in text.split('\n') {
                        spawn_quake_text(p, line, px, 1.0);
                    }
                });
            }
            cache.0.clone_from(text);
        }
    }
}

/// `CG_DrawLagometer`: frame interpolation (top) and snapshot ping / drops (bottom).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_lagometer_system(
    screen: Option<Res<State<UiScreen>>>,
    hud: Res<HudViewModel>,
    cvars: Res<CvarStore>,
    netgraph: Res<NetGraphHistory>,
    layout: Option<Res<HudLayout>>,
    mut frames: Local<VecDeque<i32>>,
    mut snaps_buf: Local<Vec<NetGraphSample>>,
    mut root: Query<&mut Node, (With<LagometerRoot>, Without<LagBar>)>,
    mut bars: Query<
        (
            &LagBar,
            &ComputedNode,
            &mut UiTransform,
            &mut BackgroundColor,
        ),
        Without<LagometerRoot>,
    >,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }
    let visible = cvars.0.get_i32("cg_lagometer").unwrap_or(0) != 0
        && hud.feedback.lag_frame_offset_ms.is_some()
        && layout.as_ref().is_none_or(|l| l.draws("lagometer"));
    for mut node in &mut root {
        let display = if visible {
            Display::Flex
        } else {
            Display::None
        };
        if node.display != display {
            node.display = display;
        }
    }
    if let Some(offset) = hud.feedback.lag_frame_offset_ms {
        frames.push_back(offset);
        while frames.len() > LAG_COLUMNS {
            frames.pop_front();
        }
    }
    if !visible {
        return;
    }
    snaps_buf.clear();
    let skip = netgraph.len().saturating_sub(LAG_COLUMNS);
    snaps_buf.extend(netgraph.iter().skip(skip).copied());
    for (bar, computed, mut transform, mut bg) in &mut bars {
        let (top, height, color) = if bar.snapshot {
            let idx = (bar.column + snaps_buf.len()).checked_sub(LAG_COLUMNS);
            match idx.and_then(|i| snaps_buf.get(i)) {
                None => (100.0, 0.0, Color::NONE),
                Some(s) => match lagometer_column(0, s.snapshot_latency_ms, s.packet_loss_pct).1 {
                    None => (50.0, 50.0, Color::srgb(1.0, 0.0, 0.0)),
                    Some(f) => (100.0 - f * 50.0, f * 50.0, Color::srgb(0.0, 1.0, 0.0)),
                },
            }
        } else {
            let idx = (bar.column + frames.len()).checked_sub(LAG_COLUMNS);
            match idx.and_then(|i| frames.get(i)) {
                None => (25.0, 0.0, Color::NONE),
                Some(&offset) => {
                    let f = lagometer_column(offset, 0.0, 0.0).0;
                    if f > 0.0 {
                        (25.0 - f * 25.0, f * 25.0, Color::srgb(1.0, 1.0, 0.0))
                    } else {
                        (25.0, -f * 25.0, Color::srgb(0.0, 0.0, 1.0))
                    }
                }
            }
        };
        let section = if bar.snapshot { 50.0 } else { 0.0 };
        let target = lag_bar_transform(top - section, height, computed.size().y);
        if *transform != target {
            *transform = target;
        }
        if bg.0 != color {
            bg.0 = color;
        }
    }
}

/// Places a lagometer bar extent (`top_pct` / `height_pct`, percent of the lagometer measured
/// from the top of the bar's half) on its fixed half-height node through a [`UiTransform`]
/// (scale + translation about the node centre) instead of mutating `Node::{top, height}`.
/// Edges snap to the node's physical pixels like layout rounding (`section_px == 0` before the
/// first layout).
fn lag_bar_transform(top_pct: f32, height_pct: f32, section_px: f32) -> UiTransform {
    let mut a = top_pct / 50.0;
    let mut b = (top_pct + height_pct) / 50.0;
    if section_px > 0.0 {
        a = (a * section_px).round() / section_px;
        b = (b * section_px).round() / section_px;
    }
    UiTransform {
        translation: Val2::new(Val::Px(0.0), Val::Percent(((a + b) * 0.5 - 0.5) * 100.0)),
        scale: Vec2::new(1.0, (b - a).max(0.0)),
        ..UiTransform::IDENTITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lag_bar_transform_maps_extent_onto_the_fixed_half() {
        // Full half: identity.
        let full = lag_bar_transform(0.0, 50.0, 100.0);
        assert_eq!(full.scale, Vec2::ONE);
        assert_eq!(full.translation, Val2::new(Val::Px(0.0), Val::Percent(0.0)));
        // Lower half of the section (`top 25 %, height 25 %` of the lagometer).
        let lower = lag_bar_transform(25.0, 25.0, 100.0);
        assert_eq!(lower.scale, Vec2::new(1.0, 0.5));
        assert_eq!(
            lower.translation,
            Val2::new(Val::Px(0.0), Val::Percent(25.0))
        );
        // Empty bar collapses.
        assert_eq!(lag_bar_transform(25.0, 0.0, 100.0).scale.y, 0.0);
        // Edges snap to whole pixels of a 10 px section: 0.33 -> 0.3.
        let snapped = lag_bar_transform(0.0, 16.5, 10.0);
        assert!((snapped.scale.y - 0.3).abs() < 1e-6);
    }

    #[test]
    fn timer_set_30_wraps_every_30_seconds() {
        let limit = 20 * 60_000;
        let set = 10_000;
        assert_eq!(spawn_timer_secs(limit, 10_000, set, 30), Some(30));
        assert_eq!(spawn_timer_secs(limit, 11_000, set, 30), Some(29));
        assert_eq!(spawn_timer_secs(limit, 39_000, set, 30), Some(1));
        assert_eq!(spawn_timer_secs(limit, 40_000, set, 30), Some(30));
        assert_eq!(spawn_timer_secs(limit, 41_000, set, 30), Some(29));
        assert_eq!(spawn_timer_secs(0, 41_000, set, 30), Some(29));
        assert_eq!(spawn_timer_secs(limit, 41_000, -1, 30), None);
        assert_eq!(spawn_timer_secs(limit, 41_000, set, 0), None);
    }

    #[test]
    fn sharetimer_formats_next_spawn() {
        // 10:42 left, spawn in 12 s -> enemy spawns at :30.
        let cmd = sharetimer_command(642_000, 12, 30, "", false, false);
        assert_eq!(cmd, "say_team Enemy spawns every 30 seconds: next at 30");
        let cmd = sharetimer_command(
            605_000,
            12,
            20,
            "next ${nextspawn} / ${enemylimbotime}",
            true,
            true,
        );
        assert_eq!(cmd, "say_buddy [nol]next 53 / 20");
    }

    #[test]
    fn readout_formatting() {
        assert_eq!(format_speed(320.0, 400.0, 0), "320.0 UPS\n400.0 MAX");
        assert_eq!(format_speed(155.8, 155.8, 1), "10.0 KPH\n10.0 MAX");
        assert_eq!(format_clock_utc(86_400 + 3_723), "01:02:03");
        assert_eq!(reinforce_color_code(3, 5, Team::Allies), '1');
        assert_eq!(reinforce_color_code(12, 5, Team::Allies), '4');
    }

    #[test]
    fn lagometer_marks_dropped_snapshots() {
        assert_eq!(lagometer_column(25, 150.0, 0.0), (0.5, Some(0.5)));
        assert_eq!(lagometer_column(-100, 900.0, 50.0), (-1.0, None));
    }
}
