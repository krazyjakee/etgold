//! Streaming `.pk3` destination for transports outside this crate (ETGold QuicDL over QUIC).

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use super::{
    Pk3DownloadTarget, create_exclusive_temp_file, sanitized_to_forward_slash, temp_path_for,
    verify_and_commit,
};
use crate::error::VfsError;
use crate::path::sanitize_local_download_path;

/// Writes a `.pk3` received by another transport into `<home>/<local>.tmp` and moves it into place
/// with the same checks as HTTP and UDP downloads: announced size, ZIP structure and the
/// `sv_referencedPaks` checksum. Dropping an uncommitted sink deletes the partial file.
#[derive(Debug)]
pub struct Pk3DownloadSink {
    target_path: PathBuf,
    tmp_path: PathBuf,
    rel_display: String,
    writer: Option<BufWriter<File>>,
    bytes_written: u64,
    max_bytes: u64,
    expected_size: Option<u64>,
    expected_checksum: Option<i32>,
    committed: bool,
}

impl Pk3DownloadSink {
    /// Creates (or truncates) `<home>/<target.local>.tmp`. `target.local` is sanitized like every
    /// other download destination; sizes above `max_bytes` are refused.
    pub fn create(
        home: &Path,
        target: &Pk3DownloadTarget<'_>,
        max_bytes: u64,
    ) -> Result<Self, VfsError> {
        if let Some(len) = target.expected_size
            && len > max_bytes
        {
            return Err(VfsError::DownloadTooLarge {
                received: len,
                limit: max_bytes,
            });
        }
        let sanitized = sanitize_local_download_path(target.local)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);
        let target_path = home.join(&sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = temp_path_for(&target_path);
        let file = create_exclusive_temp_file(&tmp_path)?;
        Ok(Self {
            target_path,
            tmp_path,
            rel_display,
            writer: Some(BufWriter::with_capacity(256 * 1024, file)),
            bytes_written: 0,
            max_bytes,
            expected_size: target.expected_size,
            expected_checksum: target.expected_checksum,
            committed: false,
        })
    }

    /// Sanitized destination (`<mod>/dlcache/<file>.pk3`) for progress reports.
    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.rel_display
    }

    /// Bytes written so far (the resume offset after a dropped connection).
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Sets the size the sender announced; the committed file must match it.
    pub fn set_expected_size(&mut self, size: u64) -> Result<(), VfsError> {
        if size > self.max_bytes {
            return Err(VfsError::DownloadTooLarge {
                received: size,
                limit: self.max_bytes,
            });
        }
        if let Some(expected) = self.expected_size
            && expected != size
        {
            return Err(VfsError::IncompleteDownload {
                received: size,
                expected,
            });
        }
        self.expected_size = Some(size);
        Ok(())
    }

    /// Appends `data`, enforcing the size limit and the announced size.
    pub fn write(&mut self, data: &[u8]) -> Result<(), VfsError> {
        let total = self.bytes_written.saturating_add(data.len() as u64);
        let limit = self
            .expected_size
            .unwrap_or(self.max_bytes)
            .min(self.max_bytes);
        if total > limit {
            return Err(VfsError::DownloadTooLarge {
                received: total,
                limit,
            });
        }
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| VfsError::DownloadProtocol("download sink is closed".to_owned()))?;
        writer.write_all(data)?;
        self.bytes_written = total;
        Ok(())
    }

    /// Flushes, verifies and atomically renames the file to its final `.pk3` path.
    pub fn commit(mut self) -> Result<PathBuf, VfsError> {
        if let Some(mut writer) = self.writer.take() {
            writer.flush()?;
        }
        verify_and_commit(
            &self.tmp_path,
            &self.target_path,
            &self.rel_display,
            self.bytes_written,
            self.expected_size,
            self.expected_checksum,
            true,
        )?;
        self.committed = true;
        Ok(self.target_path.clone())
    }
}

impl Drop for Pk3DownloadSink {
    fn drop(&mut self) {
        if !self.committed {
            self.writer.take();
            let _ = fs::remove_file(&self.tmp_path);
        }
    }
}
