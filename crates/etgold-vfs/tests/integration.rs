//! Consolidated integration test harness for `etgold-vfs`.

mod integration {
    mod mirror_integration;
    mod vfs_integration;

    use etgold_vfs::{HttpDownloadConfig, HttpDownloader};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Minimal std-only temporary directory guard (no external dev-dependency needed).
    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "etgold-vfs-test-{}-{}-{}",
                label,
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("failed to create temp test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Build an in-memory `.pk3` byte buffer for HTTP/UDP transfer tests.
    fn build_pk3_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for &(name, data) in files {
                writer.start_file(name, opts).expect("start file");
                writer.write_all(data).expect("write file");
            }
            writer.finish().expect("finish zip");
        }
        cursor.into_inner()
    }

    /// One canned HTTP/1.1 response per accepted connection; returns the captured request heads.
    fn serve_http(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost");
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                requests.push(String::from_utf8_lossy(&req_buf[..n]).into_owned());
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
            requests
        });
        (format!("127.0.0.1:{}", addr.port()), handle)
    }

    fn lan_downloader() -> HttpDownloader {
        HttpDownloader::new(HttpDownloadConfig {
            allow_private_hosts: true,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            ..HttpDownloadConfig::default()
        })
    }
}
