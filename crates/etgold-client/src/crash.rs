//! Crash reports (#101), after ET:Legacy `src/sys/sys_main.c` (`Sys_SigHandler`, backtrace
//! output) and `src/qcommon/common.c` (`com_crashed`).
//!
//! - [`install_panic_hook`] (called first thing in `main`) writes
//!   `fs_homepath/<fs_game>/crash-YYYY-MM-DD-HHMMSS.log` with the panic message, a backtrace,
//!   the version, the GPU adapter and the last [`RECENT_LOG_LINES`] log lines, then chains to
//!   the previous hook.
//! - The hook (re)writes the active profile's `profile.pid`, so the next launch finds the
//!   stale pid and offers safe mode (`com_crashed`, see [`crate::profile`]); the crash prompt
//!   names the newest crash log ([`latest_crash_log`]).
//! - [`log_layers`] is the `LogPlugin::custom_layer`: the console layer from
//!   [`crate::logging`] plus [`RecentLogLayer`], which keeps the tail of the log for reports.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use bevy::app::AppExit;
use bevy::ecs::schedule::Schedules;
use bevy::log::BoxedLayer;
use bevy::prelude::*;
use bevy::render::error_handler::{ErrorType, RenderError, RenderErrorHandler, RenderErrorPolicy};
use bevy::render::renderer::RenderAdapterInfo;
use bevy::render::{ExtractSchedule, RenderApp};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

use crate::cmd::home_game_dir;
use crate::config::ConfigState;
use crate::hardware_profile::{VramBudgetSnapshot, probe_discrete_gpu_vram};
use crate::logging::LineVisitor;
use crate::ui::CvarStore;

/// Log lines kept for crash reports.
pub const RECENT_LOG_LINES: usize = 200;
/// Crash log file name prefix.
pub const CRASH_LOG_PREFIX: &str = "crash-";

/// Where and what to report, updated while the client runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrashContext {
    /// `fs_homepath/<fs_game>`: crash logs are written here (else the temp dir).
    pub log_dir: Option<PathBuf>,
    /// Active profile folder, whose `profile.pid` must survive a crash.
    pub profile_dir: Option<PathBuf>,
    /// GPU adapter description.
    pub gpu: Option<String>,
}

static CONTEXT: Mutex<CrashContext> = Mutex::new(CrashContext {
    log_dir: None,
    profile_dir: None,
    gpu: None,
});
static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static IN_HOOK: AtomicBool = AtomicBool::new(false);
static RENDER_ERROR_HANDLED: AtomicBool = AtomicBool::new(false);
static FATAL_RENDER_ERROR: Mutex<Option<FatalRenderError>> = Mutex::new(None);

/// User-facing title and body for a fatal GPU rendering error (such as `OutOfMemory` or
/// `DeviceLost`), displayed after the fullscreen window and local server have shut down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FatalRenderError {
    /// Dialog / heading title.
    pub title: String,
    /// Actionable explanation, GPU/VRAM details, and crash report path if written.
    pub message: String,
}

/// Takes any fatal rendering error captured during the Bevy session so `main` can display it
/// after `app.run()` finishes tearing down the window and embedded dedicated server.
#[must_use]
pub fn take_fatal_render_error() -> Option<FatalRenderError> {
    FATAL_RENDER_ERROR
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

fn set_fatal_render_error(error: FatalRenderError) {
    if let Ok(mut slot) = FATAL_RENDER_ERROR.lock() {
        *slot = Some(error);
    }
}

/// Replaces the crash context.
pub fn set_context(context: CrashContext) {
    if let Ok(mut current) = CONTEXT.lock() {
        *current = context;
    }
}

/// A copy of the current crash context.
#[must_use]
pub fn context() -> CrashContext {
    CONTEXT.lock().map(|c| c.clone()).unwrap_or_default()
}

/// Sets only the crash log folder (used by `main` before the cvars exist).
pub fn set_log_dir(dir: PathBuf) {
    if let Ok(mut current) = CONTEXT.lock() {
        current.log_dir = Some(dir);
    }
}

/// Appends a line to the recent-log ring.
pub fn record_log_line(line: String) {
    if let Ok(mut lines) = RECENT.lock() {
        while lines.len() >= RECENT_LOG_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }
}

/// The recent-log ring, oldest first. Never blocks (empty if the lock is busy).
#[must_use]
pub fn recent_log_lines() -> Vec<String> {
    RECENT
        .try_lock()
        .map(|lines| lines.iter().cloned().collect())
        .unwrap_or_default()
}

/// Client version string (`ETGold 0.1.0 linux-x86_64`).
#[must_use]
pub fn version_string() -> String {
    format!(
        "ETGold {} {}-{}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// Everything written to a crash log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReport {
    /// Seconds since the Unix epoch.
    pub unix_secs: u64,
    /// [`version_string`].
    pub version: String,
    /// GPU adapter, if known.
    pub gpu: Option<String>,
    /// Panicking thread name.
    pub thread: String,
    /// Panic message.
    pub message: String,
    /// `file:line:column`, if known.
    pub location: Option<String>,
    /// Rendered backtrace.
    pub backtrace: String,
    /// Recent log lines, oldest first.
    pub log_lines: Vec<String>,
}

/// `YYYY-MM-DD-HHMMSS` (UTC).
#[must_use]
pub fn utc_stamp(unix_secs: u64) -> String {
    crate::screenshot::autoscreenshot_name("", unix_secs)
        .trim_end_matches('-')
        .to_owned()
}

/// `crash-YYYY-MM-DD-HHMMSS.log`.
#[must_use]
pub fn crash_log_name(unix_secs: u64) -> String {
    format!("{CRASH_LOG_PREFIX}{}.log", utc_stamp(unix_secs))
}

/// Renders the crash log text.
#[must_use]
pub fn format_crash_report(report: &CrashReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "ETGold crash report");
    let _ = writeln!(out, "===================");
    let _ = writeln!(out, "Time:     {} UTC", utc_stamp(report.unix_secs));
    let _ = writeln!(out, "Version:  {}", report.version);
    let build = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let _ = writeln!(out, "Build:    {build}");
    let _ = writeln!(
        out,
        "GPU:      {}",
        report.gpu.as_deref().unwrap_or("unknown")
    );
    let _ = writeln!(out, "Thread:   {}", report.thread);
    let _ = writeln!(out, "Panic:    {}", report.message);
    let _ = writeln!(
        out,
        "Location: {}",
        report.location.as_deref().unwrap_or("unknown")
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "Backtrace:");
    let _ = writeln!(out, "{}", report.backtrace.trim_end());
    let _ = writeln!(out);
    let _ = writeln!(out, "Last {} log lines:", report.log_lines.len());
    for line in &report.log_lines {
        let _ = writeln!(out, "{line}");
    }
    out
}

/// Writes `text` to `dir/name`, creating `dir`.
pub fn write_crash_log(dir: &Path, name: &str, text: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Newest `crash-*.log` in `dir` (names sort chronologically).
#[must_use]
pub fn latest_crash_log(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(CRASH_LOG_PREFIX) && n.ends_with(".log"))
        .max()
        .map(|n| dir.join(n))
}

/// Installs the crash-log panic hook in front of the current one.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // A panic inside the hook (or a second thread panicking) must not recurse.
        if !IN_HOOK.swap(true, Ordering::SeqCst) {
            handle_panic(info);
            IN_HOOK.store(false, Ordering::SeqCst);
        }
        previous(info);
    }));
}

fn handle_panic(info: &std::panic::PanicHookInfo<'_>) {
    let context = CONTEXT.try_lock().map(|c| c.clone()).unwrap_or_default();
    let unix_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let report = CrashReport {
        unix_secs,
        version: version_string(),
        gpu: context.gpu.clone(),
        thread: std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_owned(),
        message: info
            .payload_as_str()
            .unwrap_or("<non-string panic payload>")
            .to_owned(),
        location: info.location().map(ToString::to_string),
        backtrace: std::backtrace::Backtrace::force_capture().to_string(),
        log_lines: recent_log_lines(),
    };
    let dir = context.log_dir.clone().unwrap_or_else(std::env::temp_dir);
    match write_crash_log(
        &dir,
        &crash_log_name(unix_secs),
        &format_crash_report(&report),
    ) {
        Ok(path) => eprintln!("ETGold crashed; crash report written to {}", path.display()),
        Err(err) => eprintln!("ETGold crashed; couldn't write a crash report: {err}"),
    }
    // Keep (or restore) the pid file so the next launch offers safe mode.
    if let Some(profile_dir) = &context.profile_dir {
        let _ = crate::profile::write_pid(profile_dir, std::process::id());
    }
}

/// `tracing` layer feeding [`record_log_line`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RecentLogLayer;

impl<S: Subscriber> Layer<S> for RecentLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = LineVisitor::default();
        event.record(&mut visitor);
        record_log_line(format!(
            "{:>5} {}: {}{}",
            meta.level(),
            meta.target(),
            visitor.message,
            visitor.fields
        ));
    }
}

/// `LogPlugin::custom_layer`: the console layer plus [`RecentLogLayer`].
pub fn log_layers(app: &mut App) -> Option<BoxedLayer> {
    let recent: BoxedLayer = Box::new(RecentLogLayer);
    let layer: BoxedLayer = match crate::logging::console_log_layer(app) {
        Some(console) => Box::new(vec![console, recent]),
        None => recent,
    };
    Some(layer)
}

/// Formats the user-facing title and message for a fatal GPU [`RenderError`].
#[must_use]
pub fn format_render_error_dialog(
    error_type: ErrorType,
    description: &str,
    gpu: Option<&str>,
    vram: Option<VramBudgetSnapshot>,
    report_path: Option<&Path>,
) -> FatalRenderError {
    let (title, mut message) = match error_type {
        ErrorType::OutOfMemory => {
            let mut body = String::from("ETGold ran out of graphics memory (VRAM) and must close.");
            if let Some(vram) = vram {
                let _ = write!(
                    body,
                    "\n\nAvailable VRAM: {} MiB free of {} MiB total.",
                    vram.free_mb, vram.total_mb
                );
            }
            body.push_str(
                "\n\nClose other GPU-heavy applications (such as local AI models, browsers, or \
                 video tools) or lower graphics settings / texture quality / resolution, then \
                 restart ETGold.",
            );
            ("ETGold — Out of Graphics Memory".to_owned(), body)
        }
        ErrorType::DeviceLost => (
            "ETGold — Graphics Device Lost".to_owned(),
            "The graphics device was lost or reset by the driver, so ETGold must close.\n\n\
             Restart ETGold, or update your graphics driver if this keeps happening."
                .to_owned(),
        ),
        ErrorType::Validation | ErrorType::Internal => {
            let summary = summarize_render_error_detail(description);
            let mut body = format!(
                "ETGold encountered a fatal graphics error ({error_type:?}) and must close."
            );
            if !summary.is_empty() {
                let _ = write!(body, "\n\nDetail: {summary}");
            }
            ("ETGold — Graphics Error".to_owned(), body)
        }
    };

    if let Some(gpu) = gpu
        && !gpu.is_empty()
    {
        let _ = write!(message, "\n\nGPU: {gpu}");
    }
    if let Some(path) = report_path {
        let _ = write!(message, "\nCrash report: {}", path.display());
    }

    FatalRenderError { title, message }
}

fn summarize_render_error_detail(description: &str) -> String {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let first_line = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(trimmed);
    const MAX_CHARS: usize = 240;
    if first_line.chars().count() <= MAX_CHARS {
        first_line.to_owned()
    } else {
        let mut out: String = first_line.chars().take(MAX_CHARS - 1).collect();
        out.push('…');
        out
    }
}

fn write_render_error_report(
    error_type: ErrorType,
    description: &str,
    gpu: Option<&str>,
    vram: Option<VramBudgetSnapshot>,
) -> Option<PathBuf> {
    let ctx = CONTEXT.try_lock().map(|c| c.clone()).unwrap_or_default();
    let unix_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut message = format!("Fatal GPU RenderError ({error_type:?})");
    if let Some(vram) = vram {
        let _ = write!(
            message,
            " [VRAM: {} MiB free / {} MiB total]",
            vram.free_mb, vram.total_mb
        );
    }
    let trimmed_desc = description.trim();
    if !trimmed_desc.is_empty() {
        let _ = write!(message, ": {trimmed_desc}");
    }
    let report = CrashReport {
        unix_secs,
        version: version_string(),
        gpu: gpu.map(str::to_owned).or(ctx.gpu.clone()),
        thread: std::thread::current().name().unwrap_or("render").to_owned(),
        message,
        location: None,
        backtrace: std::backtrace::Backtrace::force_capture().to_string(),
        log_lines: recent_log_lines(),
    };
    let dir = ctx.log_dir.clone().unwrap_or_else(std::env::temp_dir);
    let written = write_crash_log(
        &dir,
        &crash_log_name(unix_secs),
        &format_crash_report(&report),
    )
    .ok();
    // Preserve `profile.pid` so the next launch offers safe mode (`com_crashed 1`).
    if let Some(profile_dir) = &ctx.profile_dir {
        let _ = crate::profile::write_pid(profile_dir, std::process::id());
    }
    written
}

/// Marker inserted into `RenderApp` when a fatal [`RenderError`] stops rendering so
/// [`drain_extract_commands_on_render_error_system`] flushes `ExtractSchedule` before drop.
#[derive(Resource)]
struct RenderErrorShuttingDown;

fn handle_render_error(
    error: &RenderError,
    main_world: &mut World,
    render_world: &mut World,
) -> RenderErrorPolicy {
    render_world.insert_resource(RenderErrorShuttingDown);
    if !RENDER_ERROR_HANDLED.swap(true, Ordering::SeqCst) {
        let adapter = main_world
            .get_resource::<RenderAdapterInfo>()
            .or_else(|| render_world.get_resource::<RenderAdapterInfo>());
        let gpu_label = adapter
            .map(|a| {
                describe_adapter(
                    &a.name,
                    &format!("{:?}", a.backend),
                    &a.driver,
                    &a.driver_info,
                )
            })
            .or_else(|| context().gpu);
        let vram = if matches!(error.ty, ErrorType::OutOfMemory) {
            adapter.and_then(|a| probe_discrete_gpu_vram(a.vendor, Some(a.device), &a.name))
        } else {
            None
        };
        let report_path =
            write_render_error_report(error.ty, &error.description, gpu_label.as_deref(), vram);
        let dialog = format_render_error_dialog(
            error.ty,
            &error.description,
            gpu_label.as_deref(),
            vram,
            report_path.as_deref(),
        );
        tracing::error!(
            error_type = ?error.ty,
            gpu = gpu_label.as_deref().unwrap_or("unknown"),
            free_vram_mb = vram.map(|v| v.free_mb),
            total_vram_mb = vram.map(|v| v.total_mb),
            report = ?report_path,
            "Fatal rendering error; exiting cleanly: {}",
            dialog.message.replace('\n', " ")
        );
        set_fatal_render_error(dialog);
        main_world.write_message(AppExit::error());
    }
    RenderErrorPolicy::StopRendering
}

/// Drains `ExtractSchedule` deferred command queues after a fatal [`RenderError`] switches the
/// renderer to `StopRendering`, avoiding Bevy 0.20's teardown flood of
/// `CommandQueue has un-applied commands being dropped` warnings.
fn drain_extract_commands_on_render_error_system(world: &mut World) {
    if !world.contains_resource::<RenderErrorShuttingDown>() {
        return;
    }
    world.resource_scope(|world, mut schedules: Mut<Schedules>| {
        if let Some(schedule) = schedules.get_mut(ExtractSchedule) {
            schedule.apply_deferred(world);
        }
    });
}

/// Keeps the [`CrashContext`] (log folder, profile, GPU) current and installs ETGold's graceful
/// [`RenderErrorHandler`].
pub struct EtCrashPlugin;

impl Plugin for EtCrashPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(RenderErrorHandler(handle_render_error))
            .add_systems(Last, update_crash_context_system);
        if let Some(render_app) = app.get_sub_app_mut(RenderApp)
            && let Some(update_schedule) = render_app.update_schedule
        {
            render_app.add_systems(
                update_schedule,
                drain_extract_commands_on_render_error_system,
            );
        }
    }
}

/// `"<name> (<backend>, <driver> <driver_info>)"`.
#[must_use]
pub fn describe_adapter(name: &str, backend: &str, driver: &str, driver_info: &str) -> String {
    let driver = format!("{driver} {driver_info}");
    let driver = driver.trim();
    if driver.is_empty() {
        format!("{name} ({backend})")
    } else {
        format!("{name} ({backend}, {driver})")
    }
}

fn update_crash_context_system(
    cvars: Res<CvarStore>,
    config: Res<ConfigState>,
    adapter: Option<Res<RenderAdapterInfo>>,
    mut last: Local<CrashContext>,
    mut last_cvar_gen: Local<Option<u64>>,
) {
    // Rebuilding the context allocates, so only do it when one of its inputs changed.
    let cvar_gen = cvars.0.generation();
    if *last_cvar_gen == Some(cvar_gen)
        && !config.is_changed()
        && !adapter.as_ref().is_some_and(|a| a.is_changed())
    {
        return;
    }
    *last_cvar_gen = Some(cvar_gen);
    let context = CrashContext {
        // Until the cvars resolve, keep the folder `main` set from the launch arguments.
        log_dir: home_game_dir(&cvars.0)
            .or_else(|| last.log_dir.clone())
            .or_else(|| CONTEXT.lock().ok().and_then(|c| c.log_dir.clone())),
        profile_dir: config.profile().map(|p| p.dir.clone()),
        gpu: adapter.map(|a| {
            describe_adapter(
                &a.name,
                &format!("{:?}", a.backend),
                &a.driver,
                &a.driver_info,
            )
        }),
    };
    if context != *last {
        set_context(context.clone());
        *last = context;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> CrashReport {
        CrashReport {
            unix_secs: 1_764_058_500, // 2025-11-25 08:15:00 UTC
            version: "ETGold 0.1.0 linux-x86_64".to_owned(),
            gpu: Some(describe_adapter("GeForce", "Vulkan", "NVIDIA", "550.1")),
            thread: "main".to_owned(),
            message: "index out of bounds".to_owned(),
            location: Some("src/main.rs:10:5".to_owned()),
            backtrace: "   0: etgold::main\n".to_owned(),
            log_lines: vec![
                "  WARN etgold: one".to_owned(),
                "ERROR etgold: two".to_owned(),
            ],
        }
    }

    #[test]
    fn crash_log_names_sort_by_time() {
        assert_eq!(crash_log_name(1_764_058_500), "crash-2025-11-25-081500.log");
        assert_eq!(crash_log_name(0), "crash-1970-01-01-000000.log");
        assert!(crash_log_name(1_764_058_500) < crash_log_name(1_764_058_501));
    }

    #[test]
    fn crash_report_text() {
        let text = format_crash_report(&report());
        assert!(text.starts_with("ETGold crash report\n"));
        assert!(text.contains("Time:     2025-11-25-081500 UTC\n"));
        assert!(text.contains("Version:  ETGold 0.1.0 linux-x86_64\n"));
        assert!(text.contains("GPU:      GeForce (Vulkan, NVIDIA 550.1)\n"));
        assert!(text.contains("Panic:    index out of bounds\nLocation: src/main.rs:10:5\n"));
        assert!(text.contains("Backtrace:\n   0: etgold::main\n"));
        assert!(text.ends_with("Last 2 log lines:\n  WARN etgold: one\nERROR etgold: two\n"));
        assert_eq!(describe_adapter("llvmpipe", "Gl", "", ""), "llvmpipe (Gl)");
        assert!(version_string().starts_with("ETGold "));
    }

    #[test]
    fn crash_logs_are_written_and_found() {
        let dir = std::env::temp_dir().join(format!("etgold-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(latest_crash_log(&dir), None);
        write_crash_log(&dir, &crash_log_name(100), "old").unwrap();
        let newest = write_crash_log(&dir, &crash_log_name(200), "new").unwrap();
        std::fs::write(dir.join("etconsole.log"), "x").unwrap();
        assert_eq!(latest_crash_log(&dir), Some(newest));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_log_ring_is_bounded() {
        for i in 0..(RECENT_LOG_LINES + 25) {
            record_log_line(format!("crash-ring-test {i}"));
        }
        let lines = recent_log_lines();
        assert!(lines.len() <= RECENT_LOG_LINES);
        assert_eq!(
            lines.last().map(String::as_str),
            Some("crash-ring-test 224")
        );
    }

    #[test]
    fn out_of_memory_dialog_includes_vram_gpu_and_report() {
        let dialog = format_render_error_dialog(
            ErrorType::OutOfMemory,
            "",
            Some("NVIDIA GeForce RTX 3090 (Vulkan)"),
            Some(VramBudgetSnapshot {
                total_mb: 24576,
                free_mb: 2017,
            }),
            Some(Path::new("/tmp/crash-2026-12-14-094246.log")),
        );
        assert_eq!(dialog.title, "ETGold — Out of Graphics Memory");
        assert!(dialog.message.contains("2017 MiB free of 24576 MiB total"));
        assert!(
            dialog
                .message
                .contains("GPU: NVIDIA GeForce RTX 3090 (Vulkan)")
        );
        assert!(
            dialog
                .message
                .contains("Crash report: /tmp/crash-2026-12-14-094246.log")
        );
    }

    #[test]
    fn device_lost_and_validation_dialogs_have_clear_titles() {
        let lost = format_render_error_dialog(ErrorType::DeviceLost, "", None, None, None);
        assert_eq!(lost.title, "ETGold — Graphics Device Lost");
        assert!(lost.message.contains("lost or reset"));

        let validation = format_render_error_dialog(
            ErrorType::Validation,
            "In Texture::create_view\nsecond line",
            None,
            None,
            None,
        );
        assert_eq!(validation.title, "ETGold — Graphics Error");
        assert!(
            validation
                .message
                .contains("Detail: In Texture::create_view")
        );
        assert!(!validation.message.contains("second line"));
    }
}
