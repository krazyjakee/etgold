//! id Tech 3 UDP `svc_download` block reassembly into a `.pk3`.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use super::{
    DownloadProgress, create_exclusive_temp_file, sanitized_to_forward_slash, temp_path_for,
    verify_and_commit,
};
use crate::error::VfsError;
use crate::path::sanitize_local_download_path;

/// Outcome of feeding one `svc_download` block into [`UdpDownloadSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UdpBlockStatus {
    /// Block was accepted and appended; caller should acknowledge and request `next_block`.
    InProgress {
        /// Next sequential block index expected.
        next_block: u32,
        /// Cumulative bytes written so far.
        bytes_received: u64,
    },
    /// Duplicate/retransmitted block (`block_num < expected_block`); safely ignored.
    Duplicate {
        /// Next sequential block index still expected.
        expected_block: u32,
    },
    /// Empty EOF block received: temporary file flushed, verified (announced size, non-empty, and
    /// ZIP structure + checksum when a checksum is expected) and atomically renamed to `.pk3`.
    Completed {
        /// Final `.pk3` path on disk.
        path: PathBuf,
        /// Total bytes written.
        bytes_received: u64,
    },
}

/// Sequential id Tech 3 `svc_download` UDP block reassembler.
///
/// Writes incoming blocks to a `.tmp` file under `home_path` and atomically renames it to the
/// sanitized `<mod>/<filename>.pk3` destination upon receiving an empty EOF block. If dropped
/// before completion, any partial `.tmp` file is automatically removed.
pub struct UdpDownloadSession {
    rel_display: String,
    target_path: PathBuf,
    tmp_path: PathBuf,
    writer: Option<BufWriter<File>>,
    expected_block: u32,
    bytes_received: u64,
    max_bytes: u64,
    expected_size: Option<u64>,
    expected_checksum: Option<i32>,
    completed: bool,
}

impl std::fmt::Debug for UdpDownloadSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UdpDownloadSession")
            .field("file", &self.rel_display)
            .field("target_path", &self.target_path)
            .field("expected_block", &self.expected_block)
            .field("bytes_received", &self.bytes_received)
            .field("max_bytes", &self.max_bytes)
            .field("expected_size", &self.expected_size)
            .field("expected_checksum", &self.expected_checksum)
            .field("completed", &self.completed)
            .finish()
    }
}

impl UdpDownloadSession {
    /// Begin a new UDP download session for `rel_path` (`<mod>/<filename>.pk3` or
    /// `<mod>/dlcache/<filename>.pk3`) under `home_path`.
    pub fn start(home_path: &Path, rel_path: &str, max_bytes: u64) -> Result<Self, VfsError> {
        let sanitized = sanitize_local_download_path(rel_path)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);
        let target_path = home_path.join(&sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = temp_path_for(&target_path);
        let file = create_exclusive_temp_file(&tmp_path)?;

        Ok(Self {
            rel_display,
            target_path,
            tmp_path,
            writer: Some(BufWriter::new(file)),
            expected_block: 0,
            bytes_received: 0,
            max_bytes,
            expected_size: None,
            expected_checksum: None,
            completed: false,
        })
    }

    /// Sets the file size announced by the server (`svc_download` block 0); the finished file
    /// must match it exactly. Sizes above `max_bytes` fail immediately.
    pub fn set_expected_size(&mut self, size: Option<u64>) -> Result<(), VfsError> {
        if let Some(len) = size
            && len > self.max_bytes
        {
            self.abort();
            return Err(VfsError::DownloadTooLarge {
                received: len,
                limit: self.max_bytes,
            });
        }
        self.expected_size = size;
        Ok(())
    }

    /// Sets the unkeyed pak checksum (`sv_referencedPaks`) the finished file must match; with a
    /// checksum set, the finished file must also open as a ZIP archive.
    pub fn set_expected_checksum(&mut self, checksum: Option<i32>) {
        self.expected_checksum = checksum;
    }

    /// Process an incoming `svc_download` block `(block_num, data)`.
    ///
    /// - If `block_num < expected_block`, returns [`UdpBlockStatus::Duplicate`].
    /// - If `block_num > expected_block`, returns [`VfsError::UnexpectedDownloadBlock`] without
    ///   aborting the session so the caller can re-request `expected_block`.
    /// - If `block_num == expected_block` and `data` is empty, flushes, verifies the announced
    ///   size, that the file is non-empty and (with an expected checksum) its ZIP structure and
    ///   checksum, and atomically renames `.tmp` -> `.pk3`, returning
    ///   [`UdpBlockStatus::Completed`]. A verification failure deletes the `.tmp` file.
    /// - Otherwise writes `data`, advances `expected_block`, and returns
    ///   [`UdpBlockStatus::InProgress`].
    pub fn receive_block(
        &mut self,
        block_num: u32,
        data: &[u8],
    ) -> Result<UdpBlockStatus, VfsError> {
        if self.completed {
            return Err(VfsError::DownloadProtocol(
                "UDP download session is already completed".to_owned(),
            ));
        }

        if block_num < self.expected_block {
            return Ok(UdpBlockStatus::Duplicate {
                expected_block: self.expected_block,
            });
        }

        if block_num > self.expected_block {
            return Err(VfsError::UnexpectedDownloadBlock {
                expected: self.expected_block,
                got: block_num,
            });
        }

        if data.is_empty() {
            let committed = (|| -> Result<(), VfsError> {
                if let Some(mut writer) = self.writer.take() {
                    writer.flush()?;
                }
                verify_and_commit(
                    &self.tmp_path,
                    &self.target_path,
                    &self.rel_display,
                    self.bytes_received,
                    self.expected_size,
                    self.expected_checksum,
                    self.expected_checksum.is_some(),
                )
            })();
            if let Err(err) = committed {
                self.abort();
                return Err(err);
            }
            self.completed = true;
            return Ok(UdpBlockStatus::Completed {
                path: self.target_path.clone(),
                bytes_received: self.bytes_received,
            });
        }

        let new_total = self.bytes_received.saturating_add(data.len() as u64);
        let stream_limit = self
            .expected_size
            .map_or(self.max_bytes, |exp| exp.min(self.max_bytes));
        if new_total > stream_limit {
            self.abort();
            return Err(VfsError::DownloadTooLarge {
                received: new_total,
                limit: stream_limit,
            });
        }

        let writer = self.writer.as_mut().ok_or_else(|| {
            VfsError::DownloadProtocol("UDP download session writer is closed".to_owned())
        })?;
        writer.write_all(data)?;

        self.bytes_received = new_total;
        self.expected_block = self.expected_block.checked_add(1).ok_or_else(|| {
            VfsError::DownloadProtocol("UDP download block counter overflowed".to_owned())
        })?;

        Ok(UdpBlockStatus::InProgress {
            next_block: self.expected_block,
            bytes_received: self.bytes_received,
        })
    }

    /// Abort the session, closing and deleting any partial `.tmp` file.
    pub fn abort(&mut self) {
        self.writer.take();
        if !self.completed {
            let _ = fs::remove_file(&self.tmp_path);
        }
    }

    /// Next sequential block number expected from the server.
    #[must_use]
    pub fn expected_block(&self) -> u32 {
        self.expected_block
    }

    /// Total payload bytes written so far.
    #[must_use]
    pub fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// Final `.pk3` path on disk once completed.
    #[must_use]
    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    /// Temporary `.tmp` file path used while downloading.
    #[must_use]
    pub fn tmp_path(&self) -> &Path {
        &self.tmp_path
    }

    /// Returns `true` once the EOF block has been received and the file renamed.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        self.completed
    }

    /// Current progress snapshot (total size as announced by the server, if any).
    #[must_use]
    pub fn progress(&self) -> DownloadProgress {
        DownloadProgress {
            file: self.rel_display.clone(),
            bytes_received: self.bytes_received,
            total_bytes: self.expected_size,
        }
    }
}

impl Drop for UdpDownloadSession {
    fn drop(&mut self) {
        if !self.completed {
            self.abort();
        }
    }
}
