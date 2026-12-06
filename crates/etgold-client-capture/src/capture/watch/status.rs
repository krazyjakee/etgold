//! Atomic `<out>/last.json` status writer and single-line JSON control-channel replies.

use std::fmt::Write as _;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use tracing::debug;

use crate::screenshot::json_escape;

/// Status record atomically written to `<out>/last.json` after every `--watch` render or reload
/// attempt so external scripts and agents can wait on `generation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::capture) struct LastRenderStatus {
    pub generation: u64,
    pub ok: bool,
    pub map_reloaded: bool,
    pub files: Vec<String>,
    pub error: Option<String>,
}

impl LastRenderStatus {
    /// Formats this status payload as pretty-printed JSON.
    #[must_use]
    pub(super) fn to_json(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"generation\": {},", self.generation);
        let _ = writeln!(out, "  \"ok\": {},", self.ok);
        let _ = writeln!(out, "  \"map_reloaded\": {},", self.map_reloaded);
        if self.files.is_empty() {
            out.push_str("  \"files\": [],\n");
        } else {
            out.push_str("  \"files\": [\n");
            for (idx, file) in self.files.iter().enumerate() {
                let comma = if idx + 1 < self.files.len() { "," } else { "" };
                let _ = writeln!(out, "    {}{comma}", json_escape(file));
            }
            out.push_str("  ],\n");
        }
        match &self.error {
            Some(err) => {
                let _ = writeln!(out, "  \"error\": {}", json_escape(err));
            }
            None => {
                out.push_str("  \"error\": null\n");
            }
        }
        out.push_str("}\n");
        out
    }

    /// Atomically writes `<out_dir>/last.json` via a sibling temp file + rename so polling
    /// callers never observe a half-written JSON document.
    pub(in crate::capture) fn write_atomic(&self, out_dir: &Path) -> Result<PathBuf, String> {
        std::fs::create_dir_all(out_dir).map_err(|err| {
            format!(
                "failed to create watch output directory '{}': {err}",
                out_dir.display()
            )
        })?;
        let final_path = out_dir.join("last.json");
        let tmp_name = format!(".last.json.tmp.{}.{}", std::process::id(), self.generation);
        let tmp_path = out_dir.join(tmp_name);
        let body = self.to_json();
        std::fs::write(&tmp_path, body.as_bytes()).map_err(|err| {
            format!(
                "failed to write temp status '{}': {err}",
                tmp_path.display()
            )
        })?;
        if let Err(rename_err) = std::fs::rename(&tmp_path, &final_path) {
            // On non-POSIX filesystems where rename cannot overwrite an existing target, remove
            // the previous file and retry once before failing.
            #[cfg(not(unix))]
            {
                let _ = std::fs::remove_file(&final_path);
                if std::fs::rename(&tmp_path, &final_path).is_ok() {
                    return Ok(final_path);
                }
            }
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to rename '{}' to '{}': {rename_err}",
                tmp_path.display(),
                final_path.display()
            ));
        }
        Ok(final_path)
    }
}

/// Formats a simple `{"ok":true}` single-line JSON reply.
#[must_use]
pub(in crate::capture) fn format_reply_ok() -> String {
    "{\"ok\":true}".to_owned()
}

/// Formats `{"ok":true,"output":"..."}` when a console command printed non-empty output.
#[must_use]
pub(super) fn format_reply_ok_output(output: &str) -> String {
    format!("{{\"ok\":true,\"output\":{}}}", json_escape(output))
}

/// Formats `{"ok":true,"path":"...","generation":N}` for a completed `shot` command.
#[must_use]
pub(in crate::capture) fn format_reply_shot(path: &Path, generation: u64) -> String {
    format!(
        "{{\"ok\":true,\"path\":{},\"generation\":{generation}}}",
        json_escape(&path.display().to_string())
    )
}

/// Formats `{"ok":true,"generation":N,"map_reloaded":...,"files":[...]}` for `reload` / `scene`.
#[must_use]
pub(in crate::capture) fn format_reply_batch(
    generation: u64,
    map_reloaded: bool,
    files: &[String],
) -> String {
    let mut out = String::with_capacity(128);
    let _ = write!(
        out,
        "{{\"ok\":true,\"generation\":{generation},\"map_reloaded\":{map_reloaded},\"files\":["
    );
    for (idx, f) in files.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&json_escape(f));
    }
    out.push_str("]}");
    out
}

/// Formats `{"ok":false,"error":"..."}` (or includes `"generation":N` when bumped).
#[must_use]
pub(in crate::capture) fn format_reply_error(error: &str, generation: Option<u64>) -> String {
    match generation {
        Some(generation) => format!(
            "{{\"ok\":false,\"error\":{},\"generation\":{generation}}}",
            json_escape(error)
        ),
        None => format!("{{\"ok\":false,\"error\":{}}}", json_escape(error)),
    }
}

/// Where a single control-channel JSON reply line is written and flushed.
#[derive(Clone)]
pub(in crate::capture) enum ReplySink {
    Stdout,
    #[cfg(unix)]
    Socket(Arc<Mutex<UnixStream>>),
    #[cfg(test)]
    Buffer(Arc<Mutex<Vec<String>>>),
}

impl ReplySink {
    /// Writes a single JSON line followed by `\n` and flushes immediately.
    pub(in crate::capture) fn send_json_line(&self, json_line: &str) {
        let mut payload = String::with_capacity(json_line.len() + 1);
        payload.push_str(json_line);
        payload.push('\n');
        match self {
            Self::Stdout => {
                let stdout = io::stdout();
                let mut handle = stdout.lock();
                let _ = handle.write_all(payload.as_bytes());
                let _ = handle.flush();
            }
            #[cfg(unix)]
            Self::Socket(stream) => {
                if let Ok(mut guard) = stream.lock()
                    && let Err(err) = guard
                        .write_all(payload.as_bytes())
                        .and_then(|()| guard.flush())
                {
                    debug!(%err, "Control socket client closed before reply completed");
                }
            }
            #[cfg(test)]
            Self::Buffer(buf) => {
                if let Ok(mut guard) = buf.lock() {
                    guard.push(json_line.to_owned());
                }
            }
        }
    }
}
