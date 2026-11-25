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
use std::fmt::{self, Write as _};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use bevy::log::BoxedLayer;
use bevy::prelude::*;
use bevy::render::renderer::RenderAdapterInfo;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

use crate::cmd::home_game_dir;
use crate::config::ConfigState;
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

// ---------------------------------------------------------------------------------------------
// Recent-log tracing layer
// ---------------------------------------------------------------------------------------------

/// `tracing` layer feeding [`record_log_line`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RecentLogLayer;

#[derive(Default)]
struct MessageVisitor(String);

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0.push_str(value);
        } else if !field.name().starts_with("log.") {
            let _ = write!(self.0, " {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else if !field.name().starts_with("log.") {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }
}

impl<S: Subscriber> Layer<S> for RecentLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        record_log_line(format!(
            "{:>5} {}: {}",
            meta.level(),
            meta.target(),
            visitor.0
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

// ---------------------------------------------------------------------------------------------
// Bevy
// ---------------------------------------------------------------------------------------------

/// Keeps the [`CrashContext`] (log folder, profile, GPU) current.
pub struct EtCrashPlugin;

impl Plugin for EtCrashPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Last, update_crash_context_system);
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
) {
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
}
