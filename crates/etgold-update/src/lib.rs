//! In-app updates from ETGold's GitHub Releases, modeled on `worms2`'s `w2-update`.
//!
//! This crate is Bevy-free (`CONTRIBUTING.md` workspace boundary); the client's cvars,
//! console command and menus live in `etgold-client` (`diagnostics.rs`, `ui/update.rs`).
//!
//! - **Discovery** reads the `/{owner}/{repo}/releases/latest` redirect without following it, so
//!   no API token, JSON or rate-limited REST endpoint is involved. A `404` (private repository,
//!   nothing published yet) or a redirect that is not a `releases/tag/vX.Y.Z` page is "no
//!   release". Pre-release tags (`v1.0.0-rc1`) never parse, so they are never offered.
//! - **Verification**: every file is checked against the release's `SHA256SUMS.txt` before it is
//!   unpacked or saved, and downloads are refused past hard byte limits.
//! - **Bounded extraction**: archives are streamed to disk with hard byte and entry limits;
//!   absolute paths, `..`, links and layouts the release workflow never produces are refused.
//! - **Planning**: [`plan`] decides how this copy can be updated *before* anything is downloaded:
//!   in place (portable folder, `~/.local/bin`, macOS `ETGold.app`), through the Windows Inno
//!   Setup installer, or by hand ([`Install::Manual`]) for developer builds and managed installs.
//! - **Cleanup**: [`clean_previous`] removes what an earlier update left behind.
//!
//! Only files beside the executable (or the `.app` bundle) are ever written; `fs_homepath`
//! (configs, profiles, `.pk3` assets) is never touched.

mod archive;
mod install;
mod net;
mod session;

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use archive::{Entry, Limits, MAX_ARCHIVE_BYTES, MAX_ENTRIES, MAX_UNPACKED_BYTES};
pub use install::{
    Environment, Install, Target, clean_previous, clean_previous_in, developer_build, install,
    installer_args, plan, plan_in, restart, restart_command, run_installer,
};
pub use net::is_loopback_http;
pub use session::{Phase, Updater};

/// Environment variable [`restart`] sets on the replacement process: the pid of the session
/// that started it. That session may still be exiting, so the new one treats a `profile.pid`
/// naming it as a clean handoff instead of a crash.
pub const HANDOFF_PID_ENV: &str = "ETGOLD_HANDOFF_PID";

/// `owner/repo` of the canonical release repository.
pub const REPOSITORY: &str = "krazyjakee/etgold";
/// Where [`REPOSITORY`] is hosted.
pub const ORIGIN: &str = "https://github.com";
/// The canonical release repository URL: the single source of truth for the client's default
/// `com_updatefeed`, packaging metadata and docs.
pub const DEFAULT_REPOSITORY_URL: &str = "https://github.com/krazyjakee/etgold";
/// The checksum manifest every release publishes (`sha256sum` output).
pub const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
/// The largest accepted `SHA256SUMS.txt`.
const MAX_CHECKSUMS_BYTES: u64 = 64 * 1024;
/// Downloaded installers wait in the temporary folder under this prefix.
pub(crate) const INSTALLER_PREFIX: &str = "etgold-update-";
/// The error a cancelled download reports.
pub const CANCELLED: &str = "The update was cancelled.";

/// A release version: `major.minor.patch`. Pre-releases and build metadata never parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// `0.1.3` or `v0.1.3`. `0.1`, `0.01.3`, `0.1.3-rc1` and `0.1.3+build` are `None`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.').map(|part| {
            let canonical = !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            canonical.then(|| part.parse().ok()).flatten()
        });
        let version = Self {
            major: parts.next()??,
            minor: parts.next()??,
            patch: parts.next()??,
        };
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// An operating system a release is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Os {
    Linux,
    Windows,
    MacOs,
}

/// A release platform: the operating system and CPU architecture of one set of assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Platform {
    pub os: Os,
    /// `x86_64` or `aarch64`.
    pub arch: &'static str,
}

/// How a platform's portable release is packed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    TarGz,
    Zip,
}

impl Platform {
    /// The platform this was built for, when a release is published for it.
    #[must_use]
    pub fn current() -> Option<Self> {
        let os = if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            return None;
        };
        let arch = if cfg!(target_arch = "x86_64") {
            "x86_64"
        } else if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            return None;
        };
        let platform = Self { os, arch };
        platform.supported().then_some(platform)
    }

    /// Whether `.github/workflows/release.yml` builds it.
    #[must_use]
    pub fn supported(self) -> bool {
        matches!(
            (self.os, self.arch),
            (Os::Linux | Os::MacOs, "x86_64" | "aarch64") | (Os::Windows, "x86_64")
        )
    }

    /// The client binary's name inside the release archive.
    #[must_use]
    pub fn binary_name(self) -> &'static str {
        match self.os {
            Os::Windows => "etgold.exe",
            Os::Linux | Os::MacOs => "etgold",
        }
    }

    /// The portable archive: `.tgz` on Linux, `.zip` (portable folder or `ETGold.app`) elsewhere.
    #[must_use]
    pub fn archive_asset(self) -> String {
        match self.os {
            Os::Linux => format!("etgold-linux-{}.tgz", self.arch),
            Os::Windows => format!("etgold-windows-{}.zip", self.arch),
            Os::MacOs => format!("etgold-macos-{}.zip", self.arch),
        }
    }

    /// The Inno Setup installer (Windows only).
    #[must_use]
    pub fn installer_asset(self) -> Option<String> {
        (self.os == Os::Windows).then(|| format!("etgold-windows-{}-setup.exe", self.arch))
    }

    pub(crate) fn format(self) -> Format {
        match self.os {
            Os::Linux => Format::TarGz,
            Os::Windows | Os::MacOs => Format::Zip,
        }
    }
}

/// One release source: GitHub, a Gitea rehearsal host, or a local server in tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Releases {
    origin: String,
    repository: String,
    agent: String,
    platform: Option<Platform>,
    limits: Limits,
}

/// A repository path segment GitHub and Gitea accept.
fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Monotonic suffix so concurrent staging files/directories in one process never collide.
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Temporary file on disk removed automatically on drop unless persisted via [`Self::persist`].
struct StagedFile {
    path: Option<PathBuf>,
}

impl StagedFile {
    fn create_private(path: PathBuf) -> std::io::Result<(Self, File)> {
        let _ = fs::remove_file(&path);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        Ok((Self { path: Some(path) }, file))
    }

    fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or(Path::new(""))
    }

    fn persist(mut self, dest: &Path) -> std::io::Result<()> {
        let Some(src) = self.path.take() else {
            return Ok(());
        };
        if let Err(err) = fs::rename(&src, dest) {
            let _ = fs::remove_file(&src);
            return Err(err);
        }
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Verified release archive stream-extracted into a temporary directory, cleaned up on drop.
pub(crate) struct ExtractedArchive {
    root: PathBuf,
    entries: Vec<archive::StagedEntry>,
}

impl ExtractedArchive {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn entries(&self) -> &[archive::StagedEntry] {
        &self.entries
    }
}

impl Drop for ExtractedArchive {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn next_staging_path(folder: &Path, label: &str) -> PathBuf {
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    folder.join(format!(
        ".{INSTALLER_PREFIX}{label}-{}-{seq}",
        std::process::id()
    ))
}

impl Releases {
    /// The canonical GitHub repository. `client_version` names the caller in the user agent.
    #[must_use]
    pub fn github(client_version: &str) -> Self {
        Self::new(ORIGIN, REPOSITORY, client_version)
    }

    /// `origin` (`https://github.com`) and `repository` (`owner/repo`).
    #[must_use]
    pub fn new(origin: &str, repository: &str, client_version: &str) -> Self {
        Self {
            origin: origin.trim_end_matches('/').to_owned(),
            repository: repository.trim_matches('/').to_owned(),
            agent: format!("ETGold/{client_version}"),
            platform: Platform::current(),
            limits: Limits::default(),
        }
    }

    /// A repository URL: `https://github.com/owner/repo`, a Gitea host
    /// (`http://host:3030/owner/repo`) or a local test server. The last two path segments are
    /// the repository; everything before them is the origin.
    pub fn from_url(url: &str, client_version: &str) -> Result<Self, String> {
        if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("release repository URL contains control characters".to_owned());
        }
        let url = url.trim().trim_end_matches('/');
        let invalid = || format!("{url} is not a release repository URL (https://host/owner/repo)");
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .ok_or_else(invalid)?;
        let scheme = &url[..url.len() - rest.len()];
        let segments: Vec<&str> = rest.split('/').collect();
        if segments.len() < 3 || segments.iter().any(|segment| segment.is_empty()) {
            return Err(invalid());
        }
        let split = segments.len() - 2;
        if !segments[split..]
            .iter()
            .all(|segment| valid_segment(segment))
            || rest.contains(['?', '#', '@', ' '])
        {
            return Err(invalid());
        }
        let origin = format!("{scheme}{}", segments[..split].join("/"));
        Ok(Self::new(
            &origin,
            &segments[split..].join("/"),
            client_version,
        ))
    }

    /// Use `platform`'s assets instead of this build's (tests and cross-platform planning).
    #[must_use]
    pub fn with_platform(mut self, platform: Option<Platform>) -> Self {
        self.platform = platform;
        self
    }

    /// Replace the download and extraction limits.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The platform whose assets are downloaded.
    #[must_use]
    pub fn platform(&self) -> Option<Platform> {
        self.platform
    }

    /// `https://github.com/owner/repo`.
    #[must_use]
    pub fn repository_url(&self) -> String {
        format!("{}/{}", self.origin, self.repository)
    }

    /// The release's page, for players who download it themselves.
    #[must_use]
    pub fn page(&self, version: Version) -> String {
        format!("{}/releases/tag/v{version}", self.repository_url())
    }

    /// The newest release's page (a redirect on GitHub).
    #[must_use]
    pub fn latest_page(&self) -> String {
        format!("{}/releases/latest", self.repository_url())
    }

    /// Where one file of `version` is published.
    #[must_use]
    pub fn asset_url(&self, version: Version, asset: &str) -> String {
        format!(
            "{}/releases/download/v{version}/{asset}",
            self.repository_url()
        )
    }

    /// The newest published release, or `None` when none can be seen (404, a private
    /// repository, or a redirect that is not a release tag page).
    pub fn latest(&self) -> Result<Option<Version>, String> {
        let Some(location) = net::redirect(&self.latest_page(), &self.agent)? else {
            return Ok(None);
        };
        Ok(tag_version(&location))
    }

    /// The SHA-256 `SHA256SUMS.txt` publishes for `asset`.
    pub fn expected_sha256(
        &self,
        version: Version,
        asset: &str,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let sums = net::get(
            &self.asset_url(version, CHECKSUMS_ASSET),
            &self.agent,
            MAX_CHECKSUMS_BYTES,
            &mut |_, _| {},
            cancel,
        )?;
        parse_checksums(&sums, asset)
    }

    /// Streams one release file into a private temporary file in `folder`, verifying its
    /// incremental SHA-256 against `SHA256SUMS.txt` before returning.
    fn fetch_to_file(
        &self,
        folder: &Path,
        version: Version,
        asset: &str,
        sync: bool,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<StagedFile, String> {
        let expected = self.expected_sha256(version, asset, cancel)?;
        let tmp_path = next_staging_path(folder, &format!("{version}-download"));
        let (staged, file) = StagedFile::create_private(tmp_path)
            .map_err(|error| format!("Could not stage the download: {error}"))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let (_, actual) = net::get_to_writer(
            &self.asset_url(version, asset),
            &self.agent,
            self.limits.max_archive_bytes,
            &mut writer,
            progress,
            cancel,
        )?;
        writer
            .flush()
            .map_err(|error| format!("Could not flush downloaded update: {error}"))?;
        let file = writer
            .into_inner()
            .map_err(|error| format!("Could not flush downloaded update: {}", error.error()))?;
        if sync {
            file.sync_all()
                .map_err(|error| format!("Could not save downloaded update: {error}"))?;
        }
        drop(file);
        if actual != expected {
            return Err(format!(
                "{asset} does not match the SHA-256 published in {CHECKSUMS_ASSET}; nothing was \
                 installed."
            ));
        }
        Ok(staged)
    }

    /// Download `version`'s portable archive for this platform, verify its SHA-256 while
    /// streaming to a temporary file, and unpack it into [`Entry`] values. `progress` hears the
    /// bytes so far and the expected total.
    pub fn download_archive(
        &self,
        version: Version,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<Vec<Entry>, String> {
        let platform = self.platform.ok_or(NO_PLATFORM)?;
        let staged = self.fetch_to_file(
            &std::env::temp_dir(),
            version,
            &platform.archive_asset(),
            false,
            progress,
            cancel,
        )?;
        let file = File::open(staged.path())
            .map_err(|error| format!("Could not read downloaded update: {error}"))?;
        let reader = BufReader::with_capacity(64 * 1024, file);
        match platform.format() {
            Format::TarGz => archive::tar_gz_reader(reader, &self.limits),
            Format::Zip => archive::zip_reader(reader, &self.limits),
        }
    }

    /// Stream-downloads `version`'s portable archive to a temporary file, verifies its SHA-256,
    /// and stream-extracts its entries directly into a temporary directory on disk.
    pub(crate) fn download_and_extract(
        &self,
        version: Version,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<ExtractedArchive, String> {
        let platform = self.platform.ok_or(NO_PLATFORM)?;
        let temp_root = std::env::temp_dir();
        let staged = self.fetch_to_file(
            &temp_root,
            version,
            &platform.archive_asset(),
            false,
            progress,
            cancel,
        )?;
        let extract_dir = next_staging_path(&temp_root, &format!("{version}-extract"));
        let _ = fs::remove_dir_all(&extract_dir);
        fs::create_dir(&extract_dir)
            .map_err(|error| format!("Could not create staging folder: {error}"))?;
        let mut extracted = ExtractedArchive {
            root: extract_dir,
            entries: Vec::new(),
        };
        let file = File::open(staged.path())
            .map_err(|error| format!("Could not read downloaded update: {error}"))?;
        let reader = BufReader::with_capacity(64 * 1024, file);
        extracted.entries = match platform.format() {
            Format::TarGz => archive::extract_tar_gz_to_dir(reader, &extracted.root, &self.limits)?,
            Format::Zip => archive::extract_zip_to_dir(reader, &extracted.root, &self.limits)?,
        };
        drop(staged);
        Ok(extracted)
    }

    /// Download and verify `version`'s Windows installer, saving it as a fresh private file in
    /// the temporary folder for [`run_installer`].
    pub fn download_installer(
        &self,
        version: Version,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        self.download_installer_to(&std::env::temp_dir(), version, progress, cancel)
    }

    /// [`Self::download_installer`] into `folder`.
    pub fn download_installer_to(
        &self,
        folder: &Path,
        version: Version,
        progress: &mut dyn FnMut(u64, Option<u64>),
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        let asset = self
            .platform
            .and_then(Platform::installer_asset)
            .ok_or("Only the Windows release updates through an installer.")?;
        let staged = self.fetch_to_file(folder, version, &asset, true, progress, cancel)?;
        let path = folder.join(format!(
            "{INSTALLER_PREFIX}{version}-{}-setup.exe",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        staged
            .persist(&path)
            .map_err(|error| format!("Could not save the installer: {error}"))?;
        Ok(path)
    }
}

const NO_PLATFORM: &str = "No ETGold release is built for this platform.";

/// The version a `.../releases/tag/vX.Y.Z` redirect names.
pub(crate) fn tag_version(location: &str) -> Option<Version> {
    let (_, tag) = location.rsplit_once("/releases/tag/")?;
    let tag = tag.split(['?', '#']).next().unwrap_or(tag);
    Version::parse(tag.trim_end_matches('/'))
}

/// The hash `SHA256SUMS.txt` (`sha256sum` output: `<hex>  <name>` or `<hex> *<name>`) lists for
/// `asset`. Malformed lines, a bad hash or two different hashes for `asset` are refused.
pub fn parse_checksums(bytes: &[u8], asset: &str) -> Result<String, String> {
    let malformed = || format!("{CHECKSUMS_ASSET} is malformed.");
    let text = std::str::from_utf8(bytes).map_err(|_| malformed())?;
    let mut found: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (hash, name) = line.split_once(' ').ok_or_else(malformed)?;
        let name = name
            .strip_prefix(' ')
            .or_else(|| name.strip_prefix('*'))
            .ok_or_else(malformed)?;
        let name = name.strip_prefix("./").unwrap_or(name);
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(malformed());
        }
        if name != asset {
            continue;
        }
        let hash = hash.to_ascii_lowercase();
        if found.as_ref().is_some_and(|known| *known != hash) {
            return Err(format!(
                "{CHECKSUMS_ASSET} lists {asset} twice with different hashes."
            ));
        }
        found = Some(hash);
    }
    found.ok_or_else(|| format!("{CHECKSUMS_ASSET} does not list {asset}."))
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The running client, as the operating system reports it.
pub fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|error| format!("Could not find the running ETGold: {error}"))
}

#[cfg(test)]
mod tests;
