//! Frame-stepped command text buffer (`Cbuf_*` from `src/qcommon/cmd.c`).

use bevy::prelude::Resource;
use etgold_cvar::parser::next_command_span;

/// Maximum buffered command text in bytes (`MAX_CMD_BUFFER`).
pub const MAX_CMD_BUFFER: usize = 128 * 1024;

/// Pending console command text plus the `wait` frame counter.
///
/// Text is split into commands lazily, one at a time, so commands that insert text
/// (`exec`, `vstr`) or delay the rest of the buffer (`wait`) behave like ET.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandBuffer {
    text: String,
    wait: u32,
}

impl CommandBuffer {
    /// Creates an empty buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends raw text at the end of the buffer (`Cbuf_AddText`).
    ///
    /// Returns `false` (dropping the text) when the buffer would overflow.
    pub fn add_text(&mut self, text: &str) -> bool {
        if self.text.len() + text.len() > MAX_CMD_BUFFER {
            tracing::warn!("Cbuf_AddText: overflow");
            return false;
        }
        self.text.push_str(text);
        true
    }

    /// Appends `line` followed by a newline, the way the console and keybinds queue commands.
    pub fn add_line(&mut self, line: &str) -> bool {
        if self.text.len() + line.len() + 1 > MAX_CMD_BUFFER {
            tracing::warn!("Cbuf_AddText: overflow");
            return false;
        }
        self.text.push_str(line);
        self.text.push('\n');
        true
    }

    /// Inserts `text` plus a newline ahead of everything still queued (`Cbuf_InsertText`),
    /// so it runs right after the current command (used by `exec` and `vstr`).
    pub fn insert_text(&mut self, text: &str) -> bool {
        if self.text.len() + text.len() + 1 > MAX_CMD_BUFFER {
            tracing::warn!("Cbuf_InsertText overflowed");
            return false;
        }
        let mut inserted = String::with_capacity(text.len() + 1 + self.text.len());
        inserted.push_str(text);
        inserted.push('\n');
        inserted.push_str(&self.text);
        self.text = inserted;
        true
    }

    /// Delays the rest of the buffer by `frames` frames (`Cmd_Wait_f`).
    pub fn set_wait(&mut self, frames: u32) {
        self.wait = frames;
    }

    /// Remaining frames to wait before executing more text.
    #[must_use]
    pub fn wait_frames(&self) -> u32 {
        self.wait
    }

    /// Returns `true` when no command text is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The raw queued text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Drops all queued text and any pending wait.
    pub fn clear(&mut self) {
        self.text.clear();
        self.wait = 0;
    }

    /// Pops the next command to run this frame, or `None` when the buffer is empty or a
    /// `wait` is pending (in which case one wait frame is consumed, as in `Cbuf_Execute`).
    pub fn next_command(&mut self) -> Option<String> {
        if self.text.is_empty() {
            return None;
        }
        if self.wait > 0 {
            self.wait -= 1;
            return None;
        }
        let (line_len, consumed) = next_command_span(&self.text);
        let line = self.text[..line_len].to_owned();
        self.text.drain(..consumed);
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(buf: &mut CommandBuffer) -> Vec<String> {
        std::iter::from_fn(|| buf.next_command())
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect()
    }

    #[test]
    fn add_and_insert_preserve_cbuf_order() {
        let mut buf = CommandBuffer::new();
        buf.add_line("echo a; echo b");
        buf.add_line("bind x \"cg_fov 90; echo hi\"");
        assert_eq!(buf.next_command().as_deref(), Some("echo a"));
        // `exec` / `vstr` insert ahead of what is still queued.
        buf.insert_text("echo inserted1\necho inserted2");
        assert_eq!(
            drain(&mut buf),
            vec![
                "echo inserted1",
                "echo inserted2",
                "echo b",
                "bind x \"cg_fov 90; echo hi\"",
            ]
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn overflow_is_rejected() {
        let mut buf = CommandBuffer::new();
        assert!(buf.add_text(&"x".repeat(MAX_CMD_BUFFER)));
        assert!(!buf.add_line("echo"));
        assert!(!buf.insert_text("echo"));
        buf.clear();
        assert!(buf.is_empty());
    }
}
