//! Engine output routed to the console (#62).
//!
//! - [`console_log_layer`] is installed as Bevy's `LogPlugin::custom_layer`: `warn`/`error`
//!   events (and `info` while `developer 1`) are queued and appended to the console with
//!   colour codes by [`EtConsoleIoPlugin`].
//! - [`ConsolePrintEvent`] carries server `print`, chat and centerprint text into the console.
//! - `logfile 1/2` appends every console line to `fs_homepath/<fs_game>/etconsole.log` from a
//!   background thread (`2` flushes each line), like `Com_Printf` in `src/qcommon/common.c`.
//! - Console cvars: `developer`, `logfile`, `con_notifytime`, `con_numNotifies`, `con_scrollback`,
//!   and the #86 look-and-feel cvars `con_openspeed`, `con_defaultHeight`, `con_scale`,
//!   `con_background`, `con_autoclear`, `con_autochat` and `cl_consoleKeys`.

use std::collections::VecDeque;
use std::fmt::{self, Write as _};
use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use bevy::log::BoxedLayer;
use bevy::prelude::*;
use etgold_cvar::{CvarFlags, strip_colors};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

use crate::cmd::home_game_dir;
use crate::ui::console::{
    ConsolePrintEvent, DEFAULT_CONSOLE_HEIGHT, DEFAULT_CONSOLE_KEYS, DEFAULT_NOTIFY_TIME,
    DEFAULT_NUM_NOTIFIES, DEFAULT_OPEN_SPEED, DEFAULT_SCROLLBACK_LINES,
};
use crate::ui::{ConsoleState, CvarStore};

/// Log lines buffered between frames; older ones are dropped first.
pub const MAX_PENDING_LOG_LINES: usize = 1024;

/// Console log file name (`etconsole.log`).
pub const LOGFILE_NAME: &str = "etconsole.log";

/// Smallest and largest accepted `con_scrollback`.
const SCROLLBACK_RANGE: (usize, usize) = (32, 1 << 20);

/// Lines captured by [`ConsoleLogLayer`], waiting for the console, plus the `developer` switch.
#[derive(Resource, Debug, Clone, Default)]
pub struct ConsoleLogQueue {
    lines: Arc<Mutex<VecDeque<String>>>,
    developer: Arc<AtomicBool>,
}

impl ConsoleLogQueue {
    /// Queues a line, dropping the oldest beyond [`MAX_PENDING_LOG_LINES`].
    pub fn push(&self, line: String) {
        let Ok(mut lines) = self.lines.lock() else {
            return;
        };
        if lines.len() >= MAX_PENDING_LOG_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// Takes every queued line.
    #[must_use]
    pub fn drain(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|mut lines| lines.drain(..).collect())
            .unwrap_or_default()
    }

    /// Mirrors the `developer` cvar: `info` events reach the console only while set.
    pub fn set_developer(&self, enabled: bool) {
        self.developer.store(enabled, Ordering::Relaxed);
    }

    /// Whether `info` events are currently copied.
    #[must_use]
    pub fn developer(&self) -> bool {
        self.developer.load(Ordering::Relaxed)
    }
}

/// `tracing` layer copying events into a [`ConsoleLogQueue`].
#[derive(Debug, Clone)]
pub struct ConsoleLogLayer {
    queue: ConsoleLogQueue,
}

impl ConsoleLogLayer {
    /// Creates a layer feeding `queue`.
    #[must_use]
    pub fn new(queue: ConsoleLogQueue) -> Self {
        Self { queue }
    }
}

/// Colour prefix for an event level, or `None` when the level is not copied.
#[must_use]
pub fn level_prefix(level: Level, developer: bool) -> Option<&'static str> {
    if level == Level::ERROR {
        Some("^1ERROR: ")
    } else if level == Level::WARN {
        Some("^3WARNING: ")
    } else if level == Level::INFO && developer {
        Some("")
    } else {
        None
    }
}

/// Collects an event's message, its ` name=value` fields (minus `log.*` metadata) and the
/// `log` crate target.
#[derive(Default)]
pub(crate) struct LineVisitor {
    pub(crate) message: String,
    pub(crate) fields: String,
    log_target: Option<String>,
}

impl Visit for LineVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message.push_str(value),
            "log.target" => self.log_target = Some(value.to_owned()),
            name if name.starts_with("log.") => {}
            name => {
                let _ = write!(self.fields, " {name}={value}");
            }
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        match field.name() {
            "message" => {
                let _ = write!(self.message, "{value:?}");
            }
            name if name.starts_with("log.") => {}
            name => {
                let _ = write!(self.fields, " {name}={value:?}");
            }
        }
    }
}

impl<S: Subscriber> Layer<S> for ConsoleLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let Some(prefix) = level_prefix(*meta.level(), self.queue.developer()) else {
            return;
        };
        let mut visitor = LineVisitor::default();
        event.record(&mut visitor);
        let target = visitor.log_target.as_deref().unwrap_or(meta.target());
        self.queue.push(format!(
            "{prefix}^9{target}: ^7{}{}",
            visitor.message, visitor.fields
        ));
    }
}

/// `LogPlugin::custom_layer` hook: installs the console layer and its queue resource.
pub fn console_log_layer(app: &mut App) -> Option<BoxedLayer> {
    let queue = ConsoleLogQueue::default();
    app.insert_resource(queue.clone());
    Some(Box::new(ConsoleLogLayer::new(queue)))
}

/// Current `logfile` mode and target.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFileState {
    /// `0` off, `1` buffered, `2` flushed after every line.
    pub mode: i32,
    /// Open log path.
    pub path: Option<PathBuf>,
}

/// Writes stripped lines from `rx` until every sender is dropped.
pub fn write_log_lines<W: Write>(
    out: &mut W,
    rx: &Receiver<String>,
    flush_each_line: bool,
) -> io::Result<()> {
    while let Ok(line) = rx.recv() {
        writeln!(out, "{}", strip_colors(&line))?;
        if flush_each_line {
            out.flush()?;
        }
    }
    out.flush()
}

/// Opens `path` for appending and starts the background writer; dropping every returned
/// sender closes the file.
pub fn open_logfile(path: &Path, flush_each_line: bool) -> io::Result<Sender<String>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::Builder::new()
        .name("etgold-logfile".to_owned())
        .spawn(move || {
            let mut out = BufWriter::new(file);
            let opened = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let _ = writeln!(out, "logfile opened (unix time {opened})");
            let _ = write_log_lines(&mut out, &rx, flush_each_line);
        })?;
    Ok(tx)
}

/// Bevy plugin routing engine output into the console.
pub struct EtConsoleIoPlugin;

impl Plugin for EtConsoleIoPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ConsoleLogQueue>()
            .init_resource::<LogFileState>()
            .add_message::<ConsolePrintEvent>()
            .add_systems(Startup, register_console_cvars_system)
            .add_systems(First, update_console_clock_system)
            .add_systems(
                Update,
                (sync_console_cvars_system, drain_console_output_system).chain(),
            );
    }
}

fn register_console_cvars_system(mut cvars: ResMut<CvarStore>) {
    let reg = &mut cvars.0;
    let _ = reg.register("developer", "0", CvarFlags::TEMP);
    let _ = reg.register("logfile", "0", CvarFlags::TEMP | CvarFlags::PROTECTED);
    let _ = reg.register("con_drawnotify", "0", CvarFlags::ARCHIVE_ND);
    let _ = reg.register_f32("con_notifytime", DEFAULT_NOTIFY_TIME, CvarFlags::ARCHIVE_ND);
    let notifies = DEFAULT_NUM_NOTIFIES.to_string();
    let _ = reg.register("con_numNotifies", &notifies, CvarFlags::ARCHIVE_ND);
    let scrollback = DEFAULT_SCROLLBACK_LINES.to_string();
    let _ = reg.register("con_scrollback", &scrollback, CvarFlags::ARCHIVE_ND);
    let _ = reg.register_f32("con_openspeed", DEFAULT_OPEN_SPEED, CvarFlags::empty());
    let _ = reg.register_f32(
        "con_defaultHeight",
        DEFAULT_CONSOLE_HEIGHT,
        CvarFlags::ARCHIVE_ND,
    );
    let _ = reg.register_f32("con_scale", 1.0, CvarFlags::ARCHIVE_ND);
    let _ = reg.register("con_background", "", CvarFlags::ARCHIVE);
    let _ = reg.register("con_autoclear", "1", CvarFlags::ARCHIVE_ND);
    let _ = reg.register("con_autochat", "1", CvarFlags::ARCHIVE_ND);
    let _ = reg.register("cl_consoleKeys", DEFAULT_CONSOLE_KEYS, CvarFlags::ARCHIVE);
}

fn update_console_clock_system(time: Res<Time>, mut console: ResMut<ConsoleState>) {
    console.bypass_change_detection().now = time.elapsed_secs_f64();
}

fn sync_console_cvars_system(
    cvars: Res<CvarStore>,
    queue: Res<ConsoleLogQueue>,
    mut console: ResMut<ConsoleState>,
    mut logfile: ResMut<LogFileState>,
) {
    if !cvars.is_changed() {
        return;
    }
    let reg = &cvars.0;
    queue.set_developer(reg.get_bool("developer").unwrap_or(false));

    let lines = reg
        .get_i32("con_scrollback")
        .map_or(DEFAULT_SCROLLBACK_LINES, |n| {
            usize::try_from(n).unwrap_or(0)
        })
        .clamp(SCROLLBACK_RANGE.0, SCROLLBACK_RANGE.1);
    if console.max_lines != lines {
        console.set_max_lines(lines);
    }

    let mode = reg.get_i32("logfile").unwrap_or(0).clamp(0, 2);
    let path = home_game_dir(reg).map(|dir| dir.join(LOGFILE_NAME));
    if mode == logfile.mode && (mode == 0 || path == logfile.path) {
        return;
    }
    // Dropping the sender lets the writer thread flush and close the old file.
    console.log_sink = None;
    logfile.mode = mode;
    logfile.path.clone_from(&path);
    if mode == 0 {
        return;
    }
    match path {
        Some(path) => match open_logfile(&path, mode == 2) {
            Ok(tx) => console.log_sink = Some(tx),
            Err(err) => warn!(path = %path.display(), "logfile: couldn't open: {err}"),
        },
        None => warn!("logfile: fs_homepath is not set"),
    }
}

fn drain_console_output_system(
    queue: Res<ConsoleLogQueue>,
    mut prints: MessageReader<ConsolePrintEvent>,
    mut console: ResMut<ConsoleState>,
) {
    let logged = queue.drain();
    if logged.is_empty() && prints.is_empty() {
        return;
    }
    for line in &logged {
        console.print_text(line);
    }
    for ConsolePrintEvent(text) in prints.read() {
        console.print_text(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::prelude::*;

    #[test]
    fn layer_copies_warnings_and_developer_info() {
        let queue = ConsoleLogQueue::default();
        let subscriber = tracing_subscriber::registry().with(ConsoleLogLayer::new(queue.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "etgold_vfs", path = "maps/x.bsp", "missing shader");
            tracing::error!(target: "etgold_net", "connection lost");
            tracing::info!(target: "etgold_client", "hidden without developer");
            queue.set_developer(true);
            tracing::info!(target: "etgold_client", "shown with developer");
            tracing::debug!("never copied");
        });
        assert_eq!(
            queue.drain(),
            vec![
                "^3WARNING: ^9etgold_vfs: ^7missing shader path=maps/x.bsp",
                "^1ERROR: ^9etgold_net: ^7connection lost",
                "^9etgold_client: ^7shown with developer",
            ]
        );
        assert!(queue.drain().is_empty());
    }

    #[test]
    fn queue_is_bounded() {
        let queue = ConsoleLogQueue::default();
        for i in 0..MAX_PENDING_LOG_LINES + 5 {
            queue.push(i.to_string());
        }
        let lines = queue.drain();
        assert_eq!(lines.len(), MAX_PENDING_LOG_LINES);
        assert_eq!(lines[0], "5");
    }

    #[test]
    fn logfile_writer_strips_colors() {
        let (tx, rx) = mpsc::channel();
        tx.send("^1red ^7line".to_owned()).unwrap();
        tx.send("plain".to_owned()).unwrap();
        drop(tx);
        let mut out = Vec::new();
        write_log_lines(&mut out, &rx, true).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "red line\nplain\n");
    }

    #[test]
    fn logfile_appends_from_background_thread() {
        let dir = std::env::temp_dir().join(format!("etgold-logfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("etmain").join(LOGFILE_NAME);
        let tx = open_logfile(&path, true).unwrap();
        tx.send("^2hello".to_owned()).unwrap();
        drop(tx);
        let mut text = String::new();
        for _ in 0..200 {
            text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("hello") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(text.starts_with("logfile opened"));
        assert!(text.ends_with("hello\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
