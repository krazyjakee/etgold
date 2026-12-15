//! Comprehensive unit and integration tests for `etgold-vfs`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use etgold_vfs::{
    DLCACHE_DIR, DownloadProgress, HttpDownloadConfig, HttpDownloader, MAX_PK3_ENTRY_BYTES,
    Pk3DownloadTarget, PureState, UdpBlockStatus, UdpDownloadSession, Vfs, VfsConfig, VfsError,
    com_block_checksum, com_block_checksum_key, crc32_bytes, encode_crc32_table, is_public_ip,
    normalize_vfs_dir, normalize_vfs_path, pk3_file_checksum, sanitize_download_path,
    sanitize_local_download_path, validate_http_url,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::{TestDir, build_pk3_bytes, lan_downloader, serve_http};

mod downloads;
mod precedence;
mod pure;
mod scope;

/// Write a synthetic `.pk3` (ZIP) archive to `path` containing optional directory entries and
/// file entries `(name, bytes, compression)`.
fn write_synthetic_pk3(path: &Path, dirs: &[&str], files: &[(&str, &[u8], CompressionMethod)]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs for pk3");
    }
    let file = File::create(path).expect("create pk3 file");
    let mut writer = ZipWriter::new(file);

    for &dir in dirs {
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.add_directory(dir, opts).expect("add dir to pk3");
    }
    for &(name, data, method) in files {
        let opts = SimpleFileOptions::default().compression_method(method);
        writer.start_file(name, opts).expect("start file in pk3");
        writer.write_all(data).expect("write file payload to pk3");
    }

    writer.finish().expect("finish synthetic pk3");
}

fn write_loose(root: &Path, rel: &str, data: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create loose parent dir");
    }
    fs::write(full, data).expect("write loose file");
}
