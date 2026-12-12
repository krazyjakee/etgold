//! Shared atomic persistence, length-prefixed binary encoding/decoding, and coalescing
//! background write worker helpers for server-side stores (`fingerprint`, `xpsave`, evidence
//! clips, and live bot authoring).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Build a collision-free temporary sibling path in the same directory as `path` for atomic
/// write-then-rename replacement.
fn temp_sibling_path(path: &Path, fallback_stem: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| fallback_stem.to_owned());
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"))
}

/// Atomically persist `payload` to `path` via `create_dir_all` -> temp sibling -> `write_all` ->
/// `sync_all` -> `rename`, cleaning up the temp file on any error.
pub(crate) fn write_bytes_atomic(path: &Path, payload: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_sibling_path(path, "store");
    let write_result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(payload)?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

/// Construct an [`io::ErrorKind::InvalidData`] error with a static message.
pub(crate) fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Append a `u16` little-endian length-prefixed UTF-8 string truncated cleanly on a char boundary
/// to at most `max_len` bytes (clamped to `u16::MAX`).
pub(crate) fn write_str(out: &mut Vec<u8>, s: &str, max_len: usize) {
    let limit = max_len.min(usize::from(u16::MAX));
    let mut end = s.len().min(limit);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &s.as_bytes()[..end];
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Append an optional `u16` length-prefixed UTF-8 string (`0` for `None`, `1` + string for `Some`).
pub(crate) fn write_opt_str(out: &mut Vec<u8>, s: Option<&str>, max_len: usize) {
    match s {
        Some(val) => {
            out.push(1);
            write_str(out, val, max_len);
        }
        None => out.push(0),
    }
}

/// Bounds-checked little-endian binary reader cursor.
pub(crate) struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.pos == self.data.len()
    }

    pub(crate) fn read_bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| invalid_data("cursor overflow"))?;
        if end > self.data.len() {
            return Err(invalid_data("unexpected EOF in persisted store"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    pub(crate) fn read_bool(&mut self) -> io::Result<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid_data("invalid boolean byte")),
        }
    }

    pub(crate) fn read_u16(&mut self) -> io::Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn read_u32(&mut self) -> io::Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_u64(&mut self) -> io::Result<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub(crate) fn read_f32(&mut self) -> io::Result<f32> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_string(&mut self, max_len: usize) -> io::Result<String> {
        let len = usize::from(self.read_u16()?);
        if len > max_len {
            return Err(invalid_data("string length exceeds limit"));
        }
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| invalid_data("invalid UTF-8 string in persisted store"))
    }

    pub(crate) fn read_opt_string(&mut self, max_len: usize) -> io::Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string(max_len)?)),
            _ => Err(invalid_data("invalid optional string tag")),
        }
    }
}

struct QueueState<T> {
    pending: Option<T>,
    submitted_gen: u64,
    completed_gen: u64,
    writes_completed: u64,
    shutdown: bool,
}

/// Bounded single-slot coalescing background persistence worker.
///
/// Rapid updates overwrite the single pending slot so snapshots coalesce automatically without
/// unbounded queue growth. Dropping the worker flushes the latest pending snapshot (if any) and
/// joins the background thread cleanly.
pub(crate) struct CoalescingPersistWorker<T: Send + 'static> {
    shared: Arc<(Mutex<QueueState<T>>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> std::fmt::Debug for CoalescingPersistWorker<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoalescingPersistWorker")
            .field("active", &self.handle.is_some())
            .finish()
    }
}

impl<T: Send + 'static> CoalescingPersistWorker<T> {
    /// Spawn the background worker thread named `thread_name`, running `handler` for each
    /// coalesced item. If thread spawning fails, `is_active()` returns `false` so callers can fall
    /// back synchronously.
    #[must_use]
    pub(crate) fn spawn<F>(thread_name: &'static str, mut handler: F) -> Self
    where
        F: FnMut(T) + Send + 'static,
    {
        let shared = Arc::new((
            Mutex::new(QueueState {
                pending: None,
                submitted_gen: 0,
                completed_gen: 0,
                writes_completed: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = match thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                let (lock, cvar) = &*worker_shared;
                loop {
                    let (item, batch_gen) = {
                        let mut state = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if let Some(item) = state.pending.take() {
                                let gen_id = state.submitted_gen;
                                break (item, gen_id);
                            }
                            if state.shutdown {
                                return;
                            }
                            state = cvar
                                .wait(state)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };

                    handler(item);

                    let mut state = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.completed_gen = state.completed_gen.max(batch_gen);
                    state.writes_completed = state.writes_completed.saturating_add(1);
                    cvar.notify_all();
                }
            }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                tracing::warn!(
                    thread_name,
                    %err,
                    "failed to spawn persistence thread; falling back to sync saves"
                );
                None
            }
        };
        Self { shared, handle }
    }

    pub(crate) const fn is_active(&self) -> bool {
        self.handle.is_some()
    }

    pub(crate) fn enqueue(&self, item: T) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pending = Some(item);
        state.submitted_gen = state.submitted_gen.saturating_add(1);
        cvar.notify_all();
    }

    /// Block until all previously enqueued items have finished processing.
    pub(crate) fn flush(&self) {
        if self.handle.is_none() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_gen = state.submitted_gen;
        while state.completed_gen < target_gen && !state.shutdown {
            state = cvar
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    #[cfg(test)]
    pub(crate) fn writes_completed(&self) -> u64 {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .writes_completed
    }
}

impl<T: Send + 'static> Drop for CoalescingPersistWorker<T> {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
